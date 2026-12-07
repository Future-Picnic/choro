use super::*;

use crate::remote::dto::{
    AccessModeConfigurationDto, AcknowledgePocketCometTaskActionsRequest, AgentDefaultsDto,
    AgentListItemDto, AgentOriginDto, AgentSnapshotDto, AgentSyncStateDto, ApprovalDecisionDto,
    ChangedFileDto, ChoroDocumentAssetDto, ChoroDocumentDto, CommandAcceptedResponse,
    CompletedTurnDto, CompletedTurnsDto, ConfigurationCatalogDto, DiffHunkDto, DiffLineDto,
    EffortConfigurationDto, FileDiffDto, InteractionModeDto, MessageImageDto,
    ModelConfigurationDto, PendingApprovalDto, PendingOptionDto, PendingQuestionDto,
    PendingUserInputDto, PocketCometTaskAssetDto, ProjectDto, ProviderConfigurationDto,
    RepositoryDto, ShipStateDto, SyncPocketCometTaskSourcesRequest,
    SyncPocketCometTaskSourcesResponse, TimelineItemDto, UpsertChoroDocumentRequest,
    VerificationItemDto,
};
use crate::remote::{DevicePermission, RemoteCommand, RemoteError, RemoteResult};
use crate::state::agent_chat::VerificationStatus;

struct RemoteCompletedTurnContext {
    agent_id: Uuid,
    idle: bool,
    changed_files: Vec<ChangedFileDto>,
}

impl CenterArea {
    // Check the live agent mode on the UI thread, immediately before applying
    // input. Checking a snapshot in the HTTP handler would race desktop changes.
    pub(super) fn authorize_remote_agent_control(
        &self,
        agent_id: Uuid,
        permission: DevicePermission,
        cx: &Context<Self>,
    ) -> RemoteResult<()> {
        let agents = self.agents.read(cx);
        let agent = agents
            .agent(agent_id)
            .ok_or_else(|| RemoteError::not_found("agent not found"))?;
        authorize_remote_agent_mode(permission, agent.access_mode)
    }

    pub(crate) fn handle_remote_command(&mut self, command: RemoteCommand, cx: &mut Context<Self>) {
        match command {
            RemoteCommand::ExtendedRead {
                resource,
                query,
                permission,
                device_id,
                response,
            } => {
                if resource == "search" {
                    let records = self.agents.read(cx).all_records();
                    cx.spawn(async move |_, cx| {
                        let result = cx
                            .background_executor()
                            .spawn(async move { Self::remote_search_records(records, query) })
                            .await;
                        let _ = response.send(result);
                    })
                    .detach();
                } else if matches!(
                    resource.as_str(),
                    "agent" | "summary" | "diff" | "attachment"
                ) {
                    let agent = query
                        .agent_id
                        .as_deref()
                        .and_then(|v| Uuid::parse_str(v).ok())
                        .and_then(|id| {
                            self.agents
                                .read(cx)
                                .agent(id)
                                .filter(|a| !a.hidden_doc_assistant)
                                .cloned()
                        });
                    let live = agent
                        .as_ref()
                        .and_then(|a| self.agent_chats.read(cx).session(a.id))
                        .map(|s| s.timeline.clone())
                        .unwrap_or_default();
                    let base = if resource == "agent" {
                        self.remote_extended_read(
                            &resource,
                            query.clone(),
                            permission,
                            &device_id,
                            cx,
                        )
                    } else {
                        Ok(serde_json::json!({}))
                    };
                    cx.spawn(async move |_, cx| {
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                Self::finish_remote_read(
                                    resource, query, device_id, agent, live, base?,
                                )
                            })
                            .await;
                        let _ = response.send(result);
                    })
                    .detach();
                } else {
                    let result =
                        self.remote_extended_read(&resource, query, permission, &device_id, cx);
                    let _ = response.send(result);
                }
            }
            RemoteCommand::ExtendedAction {
                request,
                permission,
                response,
            } => {
                let agent_id = Uuid::parse_str(&request.agent_id).ok();
                let artifact_id = match &request.action {
                    crate::remote::protocol::Action::Checklist { checklist_id, .. } => {
                        Some(checklist_id.clone())
                    }
                    crate::remote::protocol::Action::ReviewFix { review_id, .. } => {
                        Some(review_id.clone())
                    }
                    _ => None,
                };
                let result = self.remote_extended_action(request, permission, cx);
                if result.is_err() {
                    let _ = response.send(result);
                    return;
                }
                let (revision, records) = self.agents.update(cx, |a, _| a.durable_snapshot());
                let timeline = agent_id.and_then(|id| {
                    self.agent_chats.read(cx).session(id).map(|s| {
                        (
                            id,
                            s.timeline
                                .iter()
                                .filter(|i| match i {
                                    AgentChatTimelineItem::ReviewChecklist(c) => {
                                        artifact_id.as_deref() == Some(c.id.as_str())
                                    }
                                    AgentChatTimelineItem::CodeReview(r) => {
                                        artifact_id.as_deref() == Some(r.id.as_str())
                                    }
                                    _ => false,
                                })
                                .cloned()
                                .collect::<Vec<_>>(),
                        )
                    })
                });
                let (workspace_revision, config) = self.workspace.update(cx, |w, _| w.durable_snapshot());
                cx.spawn(async move |_,cx| {
                    let saved=cx.background_executor().spawn(async move {
                        crate::state::workspace::persist_workspace_snapshot(workspace_revision, config)?;
                        crate::state::agents::persist_agent_store_snapshot(revision,records)?;
                        if let Some((id,timeline))=timeline {persist_timeline_snapshot(id,&timeline)?;}
                        Ok::<(),anyhow::Error>(())
                    }).await;
                    let _=response.send(saved.map_err(|e|RemoteError::internal(format!("Action applied but could not be saved: {e}. Refresh before retrying."))).and(result));
                }).detach();
            }
            RemoteCommand::GetConfiguration {
                permission,
                response,
            } => {
                let mut catalog = self.remote_configuration_catalog(cx);
                if permission != DevicePermission::FullAccess {
                    for p in &mut catalog.providers {
                        p.access_modes.retain(|a| a.id != "full_access");
                    }
                    catalog.defaults.access_mode = "ask_for_approval".into();
                }
                let _ = response.send(Ok(catalog));
            }
            RemoteCommand::ListProjects { response } => {
                let _ = response.send(Ok(self.remote_projects(cx)));
            }
            RemoteCommand::GetDocument {
                project_id,
                document_id,
                response,
            } => {
                let result = parse_project_id(&project_id).and_then(|project_id| {
                    self.remote_choro_document(project_id, &document_id, cx)
                });
                let _ = response.send(result);
            }
            RemoteCommand::UpsertDocument {
                project_id,
                document_id,
                request,
                response,
            } => {
                let result = parse_project_id(&project_id).and_then(|project_id| {
                    self.remote_upsert_choro_document(project_id, &document_id, request, cx)
                });
                let _ = response.send(result);
            }
            RemoteCommand::StoreDocumentAsset {
                project_id,
                document_id,
                mime,
                bytes,
                response,
            } => {
                let result = parse_project_id(&project_id).and_then(|project_id| {
                    self.remote_store_choro_document_asset(
                        project_id,
                        &document_id,
                        &mime,
                        &bytes,
                        cx,
                    )
                });
                let _ = response.send(result);
            }
            RemoteCommand::StorePocketCometTaskAsset {
                project_id,
                task_id,
                attachment_id,
                mime,
                bytes,
                response,
            } => {
                let result = parse_project_id(&project_id).and_then(|project_id| {
                    self.remote_store_pocketcomet_task_asset(
                        project_id,
                        &task_id,
                        &attachment_id,
                        &mime,
                        &bytes,
                        cx,
                    )
                });
                let _ = response.send(result);
            }
            RemoteCommand::SyncPocketCometTaskSources {
                device_id,
                request,
                response,
            } => {
                let result = self.remote_sync_pocketcomet_task_sources(&device_id, request, cx);
                let _ = response.send(result);
            }
            RemoteCommand::AcknowledgePocketCometTaskActions {
                device_id,
                request,
                response,
            } => {
                let result = self.remote_acknowledge_pocketcomet_task_actions(&device_id, request);
                let _ = response.send(result);
            }
            RemoteCommand::RemovePocketCometTaskSources {
                device_id,
                response,
            } => {
                let result = self.remote_remove_pocketcomet_task_sources(&device_id, cx);
                let _ = response.send(result);
            }
            RemoteCommand::ListAgents {
                project_id,
                response,
            } => {
                let result = parse_project_id(&project_id)
                    .and_then(|project_id| self.remote_agents(project_id, cx));
                let _ = response.send(result);
            }
            RemoteCommand::GetAgent { agent_id, response } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    let agent = self
                        .agents
                        .read(cx)
                        .agent(agent_id)
                        .cloned()
                        .filter(|agent| !agent.hidden_doc_assistant)
                        .ok_or_else(|| RemoteError::not_found("agent not found"))?;
                    let snapshot = self.remote_agent_snapshot(agent_id, cx)?;
                    Ok((agent, snapshot))
                });
                match result {
                    Ok((agent, snapshot)) if snapshot.timeline.is_empty() => {
                        cx.background_executor()
                            .spawn(async move {
                                let hydration = Self::load_chat_session_hydration(&agent);
                                let snapshot =
                                    hydrate_remote_agent_snapshot(snapshot, &agent, hydration);
                                let _ = response.send(Ok(snapshot));
                            })
                            .detach();
                    }
                    Ok((_, snapshot)) => {
                        let _ = response.send(Ok(snapshot));
                    }
                    Err(error) => {
                        let _ = response.send(Err(error));
                    }
                }
            }
            RemoteCommand::SyncAgents {
                agent_ids,
                response,
            } => {
                let result = self.remote_agent_sync_states(agent_ids, cx);
                let _ = response.send(result);
            }
            RemoteCommand::CreateAgent { request, response } => {
                let known_agents = self
                    .agents
                    .read(cx)
                    .all_records()
                    .into_iter()
                    .map(|a| a.id)
                    .collect::<std::collections::HashSet<_>>();
                let literal = request.prompt.clone();
                let recipients = request.delegation_recipient_ids.clone();
                let mode = interaction_mode(request.interaction_mode);
                match self.remote_create_agent(request, cx) {
                    Err(error) => {
                        let _ = response.send(Err(error));
                    }
                    Ok(snapshot) => {
                        let agent_id = parse_agent_id(&snapshot.agent.id).unwrap();
                        if known_agents.contains(&agent_id)
                            || self.agent_chats.read(cx).has_backend(agent_id)
                        {
                            let _ = response.send(Ok(snapshot));
                            return;
                        }
                        let (revision, records) =
                            self.agents.update(cx, |a, _| a.durable_snapshot());
                        let (workspace_revision, config) = self.workspace.update(cx, |w, _| w.durable_snapshot());
                        cx.spawn(async move |this, cx| {
                            let saved = cx.background_executor().spawn(async move {
                                crate::state::workspace::persist_workspace_snapshot(workspace_revision, config)?;
                                crate::state::agents::persist_agent_store_snapshot(revision, records)?;
                                experts::authorize(agent_id, &literal, &recipients, mode == AgentInteractionMode::Plan)?;
                                Ok::<_, anyhow::Error>(())
                            }).await;
                            let result = this.update(cx, |this, cx| {
                                saved.map_err(|e| RemoteError::internal(format!("Could not save agent before starting: {e}")))?;
                                let agent = this.agents.read(cx).agent(agent_id).cloned().ok_or_else(||RemoteError::not_found("Agent not found"))?;
                                let started = if agent.is_active_solo() { this.ensure_solo_lane_then_start(agent_id, CenterMode::Agents, cx) }
                                    else { this.start_chat_agent_in_mode(agent, CenterMode::Agents, cx) };
                                if !started { return Err(RemoteError::internal("Agent was saved but could not start. Open it to retry.")); }
                                this.remote_agent_snapshot(agent_id, cx)
                            }).unwrap_or_else(|e|Err(RemoteError::internal(e.to_string())));
                            let _ = response.send(result);
                        }).detach();
                    }
                }
            }
            RemoteCommand::OpenAgent { agent_id, response } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    let agent = self
                        .agents
                        .read(cx)
                        .agent(agent_id)
                        .cloned()
                        .ok_or_else(|| RemoteError::not_found("agent not found"))?;
                    self.workspace.update(cx, |workspace, cx| {
                        workspace.set_active(agent.project_id, cx)
                    });
                    self.agents.update(cx, |agents, cx| {
                        agents.select(agent.project_id, agent_id, cx)
                    });
                    self.stash_new_agent_composer();
                    self.set_view_mode(CenterMode::Agents, cx);
                    self.remote_agent_snapshot(agent_id, cx)
                });
                let _ = response.send(result);
            }
            RemoteCommand::UpdateAgentStatus {
                agent_id,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return self.remote_agent_snapshot(agent_id, cx);
                    }
                    if self.agents.read(cx).agent(agent_id).is_none() {
                        return Err(RemoteError::not_found("agent not found"));
                    }
                    let status = parse_wire_value::<AgentStatus>(&request.status, "status")?;
                    self.agents
                        .update(cx, |agents, cx| agents.update_status(agent_id, status, cx));
                    self.remote_agent_snapshot(agent_id, cx)
                });
                let _ = response.send(result);
            }
            RemoteCommand::CompletedTurns {
                agent_id,
                after_sequence,
                response,
            } => {
                let context = parse_agent_id(&agent_id)
                    .and_then(|agent_id| self.remote_completed_turn_context(agent_id, cx));
                cx.background_executor()
                    .spawn(async move {
                        let result = context.and_then(|context| {
                            completed_turns_from_store(context, after_sequence)
                        });
                        let _ = response.send(result);
                    })
                    .detach();
            }
            RemoteCommand::SendMessage {
                agent_id,
                permission,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    self.authorize_remote_agent_control(agent_id, permission, cx)?;
                    let text = request.text.trim();
                    if text.is_empty() {
                        return Err(RemoteError::bad_request("message text cannot be empty"));
                    }
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return Ok(CommandAcceptedResponse { accepted: true });
                    }
                    if self.agents.read(cx).agent(agent_id).is_none() {
                        return Err(RemoteError::not_found("agent not found"));
                    }
                    let mode = interaction_mode(request.interaction_mode);
                    self.agent_chats.update(cx, |chats, cx| {
                        let title = self
                            .agents
                            .read(cx)
                            .agent(agent_id)
                            .map(|agent| agent.title.clone())
                            .unwrap_or_else(|| "Agent".into());
                        chats.ensure_session(agent_id, title, cx).interaction_mode = mode;
                        chats.publish_change(agent_id, crate::state::agent_chat::ChatChangeCategories::CONTROLS, cx);
                    });
                    let agent = self.agents.read(cx).agent(agent_id).cloned().ok_or_else(|| RemoteError::not_found("agent not found"))?;
                    let paths = crate::remote::attachments::resolve(&request.attachment_ids, &request.device_id)?;
                    let stopped = self.prepare_remote_submission(&agent, text, &request.delegation_recipient_ids, mode, cx)?;
                    let mut submission = text.to_string();
                    if stopped { submission.push_str("\n\nChoro status: Bandmate delegation remains stopped. Continue only the lead conversation. Do not restart, schedule or integrate Bandmates. The user must explicitly resume or end delegation."); }
                    else if !request.delegation_recipient_ids.is_empty() { submission.push_str(&format!("\n\nThe user explicitly selected delegation recipients {:?}. Use Choro experts_list and delegation_plan with these authorized recipients. Do not use native subagents.", request.delegation_recipient_ids)); }
                    let submission=prompt_with_attached_files(&submission,&paths);
                    if self.dispatch_agent_chat_submission_with_agent(&agent, submission, Some(text.to_string()), Vec::new(), mode, cx) {
                        self.agent_chats
                            .update(cx, |chats, cx| chats.resume_queue(agent_id, cx));
                        self.agents.update(cx, |agents, cx| {
                            agents.update_status(agent_id, AgentStatus::InProgress, cx)
                        });
                    } else {
                        return Err(RemoteError::conflict("The message could not be submitted. Refresh the agent before retrying."));
                    }
                    Ok(CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::UpdateAgentConfiguration {
                agent_id,
                permission,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    self.authorize_remote_agent_control(agent_id, permission, cx)?;
                    let agent = self
                        .agents
                        .read(cx)
                        .agent(agent_id)
                        .cloned()
                        .ok_or_else(|| RemoteError::not_found("agent not found"))?;
                    if !agent.provider.is_enabled() {
                        return Err(RemoteError::bad_request("This agent's provider is disabled"));
                    }
                    let mut selected_external = None;
                    let mut selected_codex = None;
                    let mut selected_gemini = None;
                    let model = if agent.provider == AgentKind::OpenCode {
                        let external = self.workspace.read(cx).model_catalog.project(&agent.project_path).open_code
                            .models
                            .iter()
                            .find(|m| m.id == request.model)
                            .cloned()
                            .ok_or_else(|| {
                                RemoteError::bad_request("OpenCode model is not available")
                            })?;
                        selected_external = Some(external.clone());
                        AgentModel::OpenCode
                    } else if agent.provider == AgentKind::Gemini {
                        if request.model == wire_value(AgentModel::GeminiDefault) {
                            selected_gemini = Some(None);
                        } else {
                            let model = self.workspace.read(cx).model_catalog.gemini_model(&agent.project_path, &request.model)
                                .ok_or_else(|| RemoteError::bad_request("Google model is not available"))?;
                            selected_gemini = Some(Some(model));
                        }
                        AgentModel::GeminiDefault
                    } else if agent.provider == AgentKind::Codex {
                        if request.model == wire_value(AgentModel::CodexDefault) {
                            selected_codex = Some(None);
                            AgentModel::CodexDefault
                        } else if let Some(model) = self.workspace.read(cx).model_catalog.project(&agent.project_path).codex.models
                            .iter().find(|model| model.id == request.model).cloned() {
                            selected_codex = Some(Some(model));
                            AgentModel::CodexDefault
                        } else {
                            parse_wire_value::<AgentModel>(&request.model, "model")?
                        }
                    } else {
                        parse_wire_value::<AgentModel>(&request.model, "model")?
                    };
                    if !model.belongs_to(agent.provider) {
                        return Err(RemoteError::bad_request(
                            "model does not belong to this agent's provider",
                        ));
                    }
                    let effort = parse_wire_value::<AgentEffort>(&request.effort, "effort")?;
                    let mut normalized_agent = agent.clone();
                    if let Some(external) = &selected_external {
                        normalized_agent.external_model_variants = external.variants.clone();
                    }
                    if let Some(Some(model)) = &selected_codex {
                        normalized_agent.set_codex_model(model, effort);
                    }
                    let effort = normalized_agent.normalize_effort_for_model(model, effort);
                    let access_mode =
                        parse_wire_value::<AgentAccessMode>(&request.access_mode, "access mode")?;
                    if let Some(external) = selected_external {
                        self.agents.update(cx, |a, cx| {
                            a.update_external_model(
                                agent_id,
                                external.id.clone(),
                                external.name,
                                external.variants.clone(),
                                cx,
                            )
                        });
                        self.agent_chats.update(cx, |chats, cx| {
                            chats.update_external_model(
                                agent_id,
                                external.id,
                                external.variants,
                                effort,
                                cx,
                            )
                        });
                    }
                    if let Some(selected) = &selected_gemini {
                        let id = selected.as_ref().map(|model| model.id.clone());
                        let label = selected.as_ref().map(|model| model.name.clone());
                        self.agents.update(cx, |agents, cx| agents.update_gemini_model(agent_id, id.clone(), label, cx));
                        self.agent_chats.update(cx, |chats, cx| chats.update_gemini_model(agent_id, id, cx));
                    } else if let Some(selected) = &selected_codex {
                        self.agents.update(cx, |agents, cx| agents.update_codex_model(agent_id, selected.as_ref(), effort, cx));
                        self.agent_chats.update(cx, |chats, cx| chats.update_codex_model(agent_id, selected.as_ref(), effort, cx));
                    } else if agent.model != model || agent.effort != effort {
                        self.update_agent_chat_model_effort(agent_id, model, effort, cx);
                    }
                    if agent.access_mode != access_mode {
                        self.agents.update(cx, |agents, cx| {
                            agents.update_access_mode(agent_id, access_mode, cx);
                        });
                        self.agent_chats.update(cx, |chats, cx| {
                            chats.update_access_mode(agent_id, access_mode, cx);
                        });
                    }
                    self.remote_agent_snapshot(agent_id, cx)
                });
                let _ = response.send(result);
            }
            RemoteCommand::StopAgent { agent_id, response } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    if self.agents.read(cx).agent(agent_id).is_none() {
                        return Err(RemoteError::not_found("agent not found"));
                    }
                    self.request_agent_chat_stop(agent_id, cx);
                    Ok(CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::AnswerQuestion {
                agent_id,
                permission,
                request_id,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    self.authorize_remote_agent_control(agent_id, permission, cx)?;
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return Ok(CommandAcceptedResponse { accepted: true });
                    }
                    let pending = self
                        .agent_chats
                        .read(cx)
                        .session(agent_id)
                        .and_then(|session| session.pending_user_input.clone())
                        .ok_or_else(|| RemoteError::conflict("agent is not waiting for input"))?;
                    if pending.request_id != request_id {
                        return Err(RemoteError::conflict(
                            "question request is no longer active",
                        ));
                    }
                    if request.answers.len() != pending.questions.len()
                        || request
                            .answers
                            .iter()
                            .any(|answer| answer.trim().is_empty())
                    {
                        return Err(RemoteError::bad_request(
                            "provide one non-empty answer for every question",
                        ));
                    }
                    self.agent_chats.update(cx, |chats, cx| {
                        if let Some(session) = chats.sessions.get_mut(&agent_id) {
                            if let Some(pending) = session.pending_user_input.as_mut() {
                                pending.question_index = 0;
                            }
                        }
                        for (index, answer) in request.answers.iter().enumerate() {
                            chats.set_pending_user_input_custom_answer(
                                agent_id,
                                answer.trim().to_string(),
                                cx,
                            );
                            if index + 1 < request.answers.len() {
                                chats.next_pending_user_input_question(agent_id, cx);
                            }
                        }
                        chats.submit_pending_user_input(agent_id, cx);
                    });
                    self.agents.update(cx, |agents, cx| {
                        agents.update_status(agent_id, AgentStatus::InProgress, cx)
                    });
                    // Remote answers arrive as plain strings; picks come back
                    // as option labels (multi-select comma-joined). Only
                    // genuinely typed answers feed the memory-proposal pass.
                    let pairs = pending
                        .questions
                        .iter()
                        .zip(request.answers.iter())
                        .filter(|(question, answer)| {
                            !answer.trim().split(", ").all(|part| {
                                question
                                    .options
                                    .iter()
                                    .any(|option| option.label == part.trim())
                            })
                        })
                        .map(|(question, answer)| {
                            (question.question.clone(), answer.trim().to_string())
                        })
                        .collect::<Vec<_>>();
                    self.maybe_propose_memory_from_question_answers(agent_id, pairs, cx);
                    Ok(CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::ResolvePlan {
                agent_id,
                permission,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    self.authorize_remote_agent_control(agent_id, permission, cx)?;
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return Ok(CommandAcceptedResponse { accepted: true });
                    }
                    if self.agents.read(cx).agent(agent_id).is_none() {
                        return Err(RemoteError::not_found("agent not found"));
                    }
                    let plan_markdown = self
                        .agent_chats
                        .read(cx)
                        .session(agent_id)
                        .and_then(|session| session.proposed_plan.as_ref())
                        .filter(|plan| plan.implemented_at.is_none())
                        .map(|plan| plan.markdown.clone());
                    let Some(plan_markdown) = plan_markdown else {
                        return Err(RemoteError::conflict(
                            "agent has no plan awaiting a decision",
                        ));
                    };
                    let feedback = request.feedback.trim().to_string();
                    let agent=self.agents.read(cx).agent(agent_id).cloned().ok_or_else(||RemoteError::not_found("Agent not found"))?;
                    let requested_mode=if feedback.is_empty(){AgentInteractionMode::Default}else{AgentInteractionMode::Plan};
                    let stopped=self.prepare_remote_submission(&agent,&feedback,&[],requested_mode,cx)?;
                    let (submission_text, mode) = self
                        .agent_chats
                        .update(cx, |chats, cx| {
                            chats.resolve_proposed_plan_submission(agent_id, &feedback, cx)
                        })
                        .ok_or_else(|| {
                            RemoteError::conflict("agent has no plan awaiting a decision")
                        })?;
                    let submission_text=if stopped {format!("{submission_text}\n\nBandmate delegation remains stopped. Continue only this lead conversation; do not resume or integrate the team.")}else{submission_text};
                    if self.dispatch_agent_chat_submission_with_agent(&agent, submission_text, None, Vec::new(), mode, cx) {
                        self.agent_chats
                            .update(cx, |chats, cx| chats.resume_queue(agent_id, cx));
                        self.agents.update(cx, |agents, cx| {
                            agents.update_status(agent_id, AgentStatus::InProgress, cx)
                        });
                    }
                    // Phone-typed plan feedback feeds the same memory-proposal
                    // pass as desktop feedback; the card renders on desktop.
                    if !feedback.is_empty() {
                        self.maybe_propose_memory_from_plan_feedback(
                            agent_id,
                            feedback,
                            plan_markdown,
                            cx,
                        );
                    }
                    Ok(CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::DismissPlan {
                agent_id,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return Ok(CommandAcceptedResponse { accepted: true });
                    }
                    let has_plan = self
                        .agent_chats
                        .read(cx)
                        .session(agent_id)
                        .and_then(|session| session.proposed_plan.as_ref())
                        .is_some_and(|plan| plan.implemented_at.is_none());
                    if !has_plan {
                        return Err(RemoteError::conflict(
                            "agent has no plan awaiting a decision",
                        ));
                    }
                    self.agent_chats
                        .update(cx, |chats, cx| chats.dismiss_proposed_plan(agent_id, cx));
                    Ok(CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::ResolveApproval {
                agent_id,
                request_id,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return Ok(CommandAcceptedResponse { accepted: true });
                    }
                    let pending = self
                        .agent_chats
                        .read(cx)
                        .session(agent_id)
                        .and_then(|session| session.pending_approval.clone())
                        .ok_or_else(|| RemoteError::conflict("agent has no approval request"))?;
                    if pending.request_id != request_id {
                        return Err(RemoteError::conflict(
                            "approval request is no longer active",
                        ));
                    }
                    let approved = matches!(request.decision, ApprovalDecisionDto::Approve);
                    let resolved = self.agent_chats.update(cx, |chats, cx| {
                        chats.resolve_pending_approval(agent_id, &request_id, approved, cx)
                    });
                    if !resolved {
                        return Err(RemoteError::conflict(
                            "agent approval backend is no longer available",
                        ));
                    }
                    Ok(CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::CaptureVisualization {
                agent_id,
                path,
                response,
            } => {
                let agent_id = match parse_agent_id(&agent_id) {
                    Ok(agent_id) => agent_id,
                    Err(error) => {
                        let _ = response.send(Err(error));
                        return;
                    }
                };
                let Some(agent) = self.agents.read(cx).agent(agent_id).cloned() else {
                    let _ = response.send(Err(RemoteError::not_found("agent not found")));
                    return;
                };
                let context = agent_chat_visualization::ChatVisualizationContext::for_agent(&agent);
                let resolved =
                    match agent_chat_visualization::resolve_visualization_file(&context, &path) {
                        Ok(path) => path,
                        Err(_) => {
                            let _ = response.send(Err(RemoteError::not_found(
                                "visualization is not available",
                            )));
                            return;
                        }
                    };
                let is_live = self
                    .active_chat_visualization
                    .as_ref()
                    .is_some_and(|active| active.agent_id == agent_id && active.path == resolved);
                if !is_live {
                    let _ = response.send(Err(RemoteError::conflict(
                        "visualization is not live on desktop",
                    )));
                    return;
                }
                self.web_host.update(cx, move |host, _| {
                    host.capture_active_visualization_image(move |result| {
                        let result = result.map_err(RemoteError::conflict);
                        let _ = response.send(result);
                    });
                });
            }
            RemoteCommand::CaptureGeneratedImage {
                agent_id,
                path,
                response,
            } => {
                let result = parse_agent_id(&agent_id)
                    .and_then(|agent_id| self.remote_generated_image_path(agent_id, &path, cx));
                let path = match result {
                    Ok(path) => path,
                    Err(error) => {
                        let _ = response.send(Err(error));
                        return;
                    }
                };
                cx.background_executor()
                    .spawn(async move {
                        let _ = response.send(encode_generated_image_preview(&path));
                    })
                    .detach();
            }
            RemoteCommand::RequestVerificationFix {
                agent_id,
                permission,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    self.authorize_remote_agent_control(agent_id, permission, cx)?;
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return Ok(CommandAcceptedResponse { accepted: true });
                    }
                    if self.agents.read(cx).agent(agent_id).is_none() {
                        return Err(RemoteError::not_found("agent not found"));
                    }
                    let fixable = self
                        .agent_chats
                        .read(cx)
                        .session(agent_id)
                        .map(|session| fixable_verification_id(&session.timeline))
                        .unwrap_or(None);
                    if fixable.as_deref() != Some(request.verification_id.as_str()) {
                        return Err(RemoteError::conflict("verification is not awaiting fixes"));
                    }
                    self.request_agent_verification_fix(
                        agent_id,
                        request.verification_id.clone(),
                        cx,
                    );
                    Ok(CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::GetShipPreview { agent_id, response } => {
                let result = parse_agent_id(&agent_id)
                    .and_then(|agent_id| self.remote_ship_preview(agent_id, cx));
                let _ = response.send(result);
            }
            RemoteCommand::ShipAgentWork {
                agent_id,
                request,
                response,
            } => {
                let result = parse_agent_id(&agent_id).and_then(|agent_id| {
                    if !self.accept_remote_command_id(&request.client_command_id) {
                        return Ok(CommandAcceptedResponse { accepted: true });
                    }
                    self.remote_ship_agent_work(agent_id, request, cx)
                        .map(|_| CommandAcceptedResponse { accepted: true })
                });
                let _ = response.send(result);
            }
            RemoteCommand::GetFileDiff {
                agent_id,
                path,
                response,
            } => {
                let agent_id = match parse_agent_id(&agent_id) {
                    Ok(agent_id) => agent_id,
                    Err(error) => {
                        let _ = response.send(Err(error));
                        return;
                    }
                };
                let Some(agent) = self
                    .agents
                    .read(cx)
                    .agent(agent_id)
                    .cloned()
                    .filter(|agent| !agent.hidden_doc_assistant)
                else {
                    let _ = response.send(Err(RemoteError::not_found("agent not found")));
                    return;
                };
                let repo = agent.runtime_path().to_path_buf();
                let snapshot = self
                    .agent_chats
                    .read(cx)
                    .session(agent_id)
                    .and_then(|session| {
                        conversation_diff_snapshot(
                            &repo,
                            &session.changed_files,
                            &session.timeline,
                            &path,
                        )
                    });
                let Some(snapshot_id) = snapshot else {
                    let _ = response.send(Err(RemoteError::not_found(
                        "file is not attributed to this conversation",
                    )));
                    return;
                };
                cx.background_executor()
                    .spawn(async move {
                        let _ = response.send(compute_remote_file_diff(&repo, snapshot_id, &path));
                    })
                    .detach();
            }
        }
    }

    fn remote_choro_document(
        &mut self,
        project_id: ProjectId,
        document_id: &str,
        cx: &mut Context<Self>,
    ) -> RemoteResult<ChoroDocumentDto> {
        let document_id = document_id.trim();
        if document_id.is_empty() || document_id.len() > 500 {
            return Err(RemoteError::bad_request(
                "PocketComet document identity is invalid",
            ));
        }
        let synced = self
            .docs
            .update(cx, |docs, cx| {
                docs.pocketcomet_document(project_id, document_id, cx)
            })
            .map_err(|error| {
                RemoteError::internal(format!("Could not read Choro document: {error:#}"))
            })?
            .ok_or_else(|| RemoteError::not_found("synced document not found"))?;
        synced_choro_document_dto(project_id, synced)
    }

    fn remote_upsert_choro_document(
        &mut self,
        project_id: ProjectId,
        document_id: &str,
        request: UpsertChoroDocumentRequest,
        cx: &mut Context<Self>,
    ) -> RemoteResult<ChoroDocumentDto> {
        let document_id = document_id.trim();
        if document_id.is_empty() || document_id.len() > 500 {
            return Err(RemoteError::bad_request(
                "PocketComet document identity is invalid",
            ));
        }
        if request.workspace_id.trim().is_empty()
            || request.workspace_id.len() > 500
            || request.pocketcomet_project_id.trim().is_empty()
            || request.pocketcomet_project_id.len() > 500
        {
            return Err(RemoteError::bad_request(
                "PocketComet document origin is invalid",
            ));
        }

        let current = self
            .docs
            .update(cx, |docs, cx| {
                docs.pocketcomet_document(project_id, document_id, cx)
            })
            .map_err(|error| {
                RemoteError::internal(format!("Could not read Choro document: {error:#}"))
            })?;
        match (current.as_ref(), request.expected_revision.as_deref()) {
            (Some(current), Some(expected)) if current.revision != expected => {
                return Err(RemoteError::conflict(
                    "The Choro document changed since PocketComet last synced",
                ));
            }
            (None, Some(_)) => {
                return Err(RemoteError::conflict(
                    "The linked Choro document is no longer available",
                ));
            }
            (Some(current), None)
                if current.document.title != request.title.trim()
                    || current.document.blocks != request.blocks =>
            {
                return Err(RemoteError::conflict(
                    "A Choro document is already linked to this PocketComet page",
                ));
            }
            (Some(current), None) => {
                return synced_choro_document_dto(project_id, current.clone());
            }
            _ => {}
        }

        let origin = crate::state::docs::ChoroDocumentOrigin::PocketComet {
            workspace_id: request.workspace_id,
            project_id: request.pocketcomet_project_id,
            document_id: document_id.to_string(),
        };
        let synced = self
            .docs
            .update(cx, |docs, cx| {
                docs.upsert_pocketcomet_document(
                    project_id,
                    origin,
                    &request.title,
                    request.blocks,
                    cx,
                )
            })
            .map_err(|error| {
                RemoteError::internal(format!("Could not save Choro document: {error:#}"))
            })?;
        synced_choro_document_dto(project_id, synced)
    }

    fn remote_store_choro_document_asset(
        &mut self,
        project_id: ProjectId,
        document_id: &str,
        mime: &str,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> RemoteResult<ChoroDocumentAssetDto> {
        let document_id = document_id.trim();
        if document_id.is_empty() || document_id.len() > 500 {
            return Err(RemoteError::bad_request(
                "PocketComet document identity is invalid",
            ));
        }
        let url = self
            .docs
            .update(cx, |docs, cx| {
                docs.store_pocketcomet_asset(project_id, document_id, mime, bytes, cx)
            })
            .map_err(|error| {
                RemoteError::internal(format!(
                    "Could not store PocketComet document asset: {error:#}"
                ))
            })?;
        Ok(ChoroDocumentAssetDto { url })
    }

    fn remote_sync_pocketcomet_task_sources(
        &mut self,
        device_id: &str,
        request: SyncPocketCometTaskSourcesRequest,
        cx: &mut Context<Self>,
    ) -> RemoteResult<SyncPocketCometTaskSourcesResponse> {
        const MAX_SOURCES: usize = 100;
        const MAX_TASKS_PER_SOURCE: usize = 2_000;
        const MAX_ASSIGNEES_PER_SOURCE: usize = 500;

        if device_id.trim().is_empty() || device_id.len() > 500 {
            return Err(RemoteError::bad_request(
                "PocketComet device identity is invalid",
            ));
        }
        if request.sources.len() > MAX_SOURCES {
            return Err(RemoteError::bad_request(
                "PocketComet can sync at most 100 mapped projects at once",
            ));
        }
        if request.workspace_id.trim().is_empty() || request.workspace_id.len() > 500 {
            return Err(RemoteError::bad_request(
                "PocketComet workspace identity is invalid",
            ));
        }

        let projects = self.workspace.read(cx).projects.clone();
        let project_ids = projects
            .iter()
            .map(|project| project.id)
            .collect::<HashSet<_>>();
        let mut incoming = Vec::with_capacity(request.sources.len());
        let mut identities = HashSet::new();
        for source in request.sources {
            let choro_project_id = parse_project_id(&source.choro_project_id)?;
            if !project_ids.contains(&choro_project_id) {
                return Err(RemoteError::not_found("mapped Choro project not found"));
            }
            if source.workspace_id != request.workspace_id
                || source.pocketcomet_project_id.trim().is_empty()
                || source.pocketcomet_project_id.len() > 500
                || source.project_name.len() > 500
            {
                return Err(RemoteError::bad_request(
                    "PocketComet task source identity is invalid",
                ));
            }
            if source.tasks.len() > MAX_TASKS_PER_SOURCE {
                return Err(RemoteError::bad_request(
                    "A PocketComet task source can contain at most 2,000 tasks",
                ));
            }
            if source.assignees.len() > MAX_ASSIGNEES_PER_SOURCE {
                return Err(RemoteError::bad_request(
                    "A PocketComet task source can contain at most 500 assignees",
                ));
            }
            if source.statuses.len() > 100
                || source.statuses.iter().any(|status| {
                    !valid_pocketcomet_identity(&status.id)
                        || status.name.trim().is_empty()
                        || status.name.len() > 500
                })
            {
                return Err(RemoteError::bad_request(
                    "PocketComet task statuses are invalid",
                ));
            }
            for task in &source.tasks {
                if !valid_pocketcomet_identity(&task.id)
                    || !valid_pocketcomet_identity(&task.list_id)
                    || task.title.trim().is_empty()
                    || task.title.len() > 500
                    || task.description.len() > 12_000
                    || task.comments.len() > 200
                    || task.attachments.len() > 200
                {
                    return Err(RemoteError::bad_request(
                        "A PocketComet task snapshot is invalid",
                    ));
                }
                if task.comments.iter().any(|comment| {
                    !valid_pocketcomet_identity(&comment.id)
                        || comment.author_name.trim().is_empty()
                        || comment.author_name.len() > 500
                        || comment.body.len() > 20_000
                }) {
                    return Err(RemoteError::bad_request(
                        "A PocketComet task comment is invalid",
                    ));
                }
                for attachment in &task.attachments {
                    if !valid_pocketcomet_identity(&attachment.id)
                        || attachment.file_name.trim().is_empty()
                        || attachment.file_name.len() > 500
                        || ide_core::pocketcomet_task_asset_path(&attachment.asset_file).is_none()
                    {
                        return Err(RemoteError::bad_request(
                            "A PocketComet task image is invalid or unavailable",
                        ));
                    }
                }
            }
            let identity = (
                source.workspace_id.clone(),
                source.pocketcomet_project_id.clone(),
            );
            if !identities.insert(identity) {
                return Err(RemoteError::bad_request(
                    "PocketComet sent the same mapped project more than once",
                ));
            }
            incoming.push((choro_project_id, source));
        }

        let snapshot_device_id = device_id.to_string();
        let mut next_connections = projects
            .iter()
            .map(|project| {
                let retained = project
                    .task_tracker_connections
                    .iter()
                    .filter(|connection| {
                        if connection.provider != ide_core::IssueTrackerProvider::PocketComet {
                            return true;
                        }
                        ide_core::PocketCometTaskSourceSnapshot::from_connection(connection)
                            .map(|snapshot| {
                                snapshot.device_id != snapshot_device_id
                                    || snapshot.workspace_id != request.workspace_id
                            })
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                (project.id, retained)
            })
            .collect::<HashMap<_, _>>();

        for (choro_project_id, source) in incoming {
            let existing = projects.iter().find_map(|project| {
                project.task_tracker_connections.iter().find(|connection| {
                    if connection.provider != ide_core::IssueTrackerProvider::PocketComet {
                        return false;
                    }
                    ide_core::PocketCometTaskSourceSnapshot::from_connection(connection).is_ok_and(
                        |snapshot| {
                            snapshot.device_id == snapshot_device_id
                                && snapshot.workspace_id == source.workspace_id
                                && snapshot.pocketcomet_project_id == source.pocketcomet_project_id
                        },
                    )
                })
            });
            let snapshot = ide_core::PocketCometTaskSourceSnapshot {
                device_id: snapshot_device_id.clone(),
                workspace_id: source.workspace_id.clone(),
                pocketcomet_project_id: source.pocketcomet_project_id.clone(),
                project_name: source.project_name.trim().to_string(),
                statuses: source.statuses,
                assignees: source.assignees,
                tasks: source.tasks,
            };
            let provider_config_json = serde_json::to_string(&snapshot).map_err(|error| {
                RemoteError::internal(format!(
                    "Could not store the PocketComet task source: {error}"
                ))
            })?;
            let connection = ide_core::TaskTrackerConnection {
                id: existing
                    .map(|connection| connection.id)
                    .unwrap_or_else(Uuid::new_v4),
                provider: ide_core::IssueTrackerProvider::PocketComet,
                name: "PocketComet".to_string(),
                site_url: format!(
                    "pocketcomet://workspace/{}/project/{}",
                    source.workspace_id, source.pocketcomet_project_id
                ),
                email: String::new(),
                api_token: String::new(),
                source_id: Some(source.pocketcomet_project_id.clone()),
                source_name: Some(snapshot.project_name.clone()),
                source_kind: Some("project".to_string()),
                provider_config_json,
                filters_json: existing
                    .map(|connection| connection.filters_json.clone())
                    .unwrap_or_else(|| "{}".to_string()),
                board_id: None,
                board_name: Some(snapshot.project_name.clone()),
                assignee_filter: existing.and_then(|connection| connection.assignee_filter.clone()),
                assignee_account_id: existing
                    .and_then(|connection| connection.assignee_account_id.clone()),
                assignee_display_name: existing
                    .and_then(|connection| connection.assignee_display_name.clone()),
            };
            next_connections
                .entry(choro_project_id)
                .or_default()
                .push(connection);
        }

        self.workspace.update(cx, |workspace, cx| {
            for (project_id, connections) in next_connections {
                let changed = workspace
                    .projects
                    .iter()
                    .find(|project| project.id == project_id)
                    .is_some_and(|project| project.task_tracker_connections != connections);
                if changed {
                    workspace.update_task_tracker_connections(project_id, connections, cx);
                }
            }
        });
        let actions = ide_core::pending_pocketcomet_task_actions(device_id, &request.workspace_id)
            .map_err(|error| {
                RemoteError::internal(format!(
                    "Could not read pending PocketComet task actions: {error:#}"
                ))
            })?;
        Ok(SyncPocketCometTaskSourcesResponse {
            accepted: true,
            actions,
        })
    }

    fn remote_acknowledge_pocketcomet_task_actions(
        &mut self,
        device_id: &str,
        request: AcknowledgePocketCometTaskActionsRequest,
    ) -> RemoteResult<CommandAcceptedResponse> {
        if !valid_pocketcomet_identity(device_id)
            || !valid_pocketcomet_identity(&request.workspace_id)
            || request.action_ids.len() > 100
            || request
                .action_ids
                .iter()
                .any(|action_id| Uuid::parse_str(action_id).is_err())
        {
            return Err(RemoteError::bad_request(
                "PocketComet task action acknowledgement is invalid",
            ));
        }
        ide_core::acknowledge_pocketcomet_task_actions(
            device_id,
            &request.workspace_id,
            &request.action_ids,
        )
        .map_err(|error| {
            RemoteError::internal(format!(
                "Could not acknowledge PocketComet task actions: {error:#}"
            ))
        })?;
        Ok(CommandAcceptedResponse { accepted: true })
    }

    fn remote_store_pocketcomet_task_asset(
        &mut self,
        project_id: ProjectId,
        task_id: &str,
        attachment_id: &str,
        mime: &str,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> RemoteResult<PocketCometTaskAssetDto> {
        if !self
            .workspace
            .read(cx)
            .projects
            .iter()
            .any(|project| project.id == project_id)
        {
            return Err(RemoteError::not_found("mapped Choro project not found"));
        }
        if !valid_pocketcomet_identity(task_id) || !valid_pocketcomet_identity(attachment_id) {
            return Err(RemoteError::bad_request(
                "PocketComet task image identity is invalid",
            ));
        }
        let asset_file = ide_core::store_pocketcomet_task_asset(mime, bytes).map_err(|error| {
            RemoteError::internal(format!("Could not store PocketComet task image: {error:#}"))
        })?;
        Ok(PocketCometTaskAssetDto { asset_file })
    }

    fn remote_remove_pocketcomet_task_sources(
        &mut self,
        device_id: &str,
        cx: &mut Context<Self>,
    ) -> RemoteResult<CommandAcceptedResponse> {
        if device_id.trim().is_empty() || device_id.len() > 500 {
            return Err(RemoteError::bad_request(
                "PocketComet device identity is invalid",
            ));
        }
        self.workspace.update(cx, |workspace, cx| {
            workspace.remove_pocketcomet_task_sources_for_device(device_id, cx);
        });
        Ok(CommandAcceptedResponse { accepted: true })
    }

    pub(super) fn remote_projects(&self, cx: &App) -> Vec<ProjectDto> {
        let agents = self.agents.read(cx).all_records();
        self.workspace
            .read(cx)
            .projects
            .iter()
            .map(|project| ProjectDto {
                id: project.id.0.to_string(),
                name: project.name.clone(),
                agent_count: agents
                    .iter()
                    .filter(|agent| {
                        agent.project_id == project.id
                            && !agent.hidden_doc_assistant
                            && !agent
                                .origin
                                .as_ref()
                                .is_some_and(AgentOrigin::is_pocketcomet_chat)
                    })
                    .count(),
                repositories: self
                    .git_states
                    .read(cx)
                    .repositories(project.id)
                    .into_iter()
                    .filter_map(|git| {
                        let git = git.read(cx);
                        git.is_repo.then(|| RepositoryDto {
                            name: git
                                .repo_path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or("Repository")
                                .to_string(),
                            path: git.repo_path.to_string_lossy().to_string(),
                        })
                    })
                    .collect(),
            })
            .collect()
    }

    fn remote_agents(
        &self,
        project_id: ProjectId,
        cx: &App,
    ) -> RemoteResult<Vec<AgentListItemDto>> {
        if !self
            .workspace
            .read(cx)
            .projects
            .iter()
            .any(|project| project.id == project_id)
        {
            return Err(RemoteError::not_found("project not found"));
        }
        Ok(self
            .agents
            .read(cx)
            .records_for_project(project_id)
            .into_iter()
            .filter(|agent| !agent.hidden_doc_assistant)
            .map(|agent| self.remote_agent_list_item(&agent, cx))
            .collect())
    }

    pub(super) fn remote_agent_snapshot(
        &self,
        agent_id: Uuid,
        cx: &App,
    ) -> RemoteResult<AgentSnapshotDto> {
        let agent = self
            .agents
            .read(cx)
            .agent(agent_id)
            .cloned()
            .filter(|agent| !agent.hidden_doc_assistant)
            .ok_or_else(|| RemoteError::not_found("agent not found"))?;
        let project_name = self
            .workspace
            .read(cx)
            .projects
            .iter()
            .find(|project| project.id == agent.project_id)
            .map(|project| project.name.clone())
            .unwrap_or_else(|| "Unknown project".into());

        let live_session = self.agent_chats.read(cx).session(agent_id).cloned();
        let timeline = live_session
            .as_ref()
            .map(|session| session.timeline.clone())
            .unwrap_or_default();
        let pending_user_input = live_session
            .as_ref()
            .and_then(|session| session.pending_user_input.as_ref())
            .map(pending_input_dto);
        let pending_approval = live_session
            .as_ref()
            .and_then(|session| session.pending_approval.as_ref())
            .map(pending_approval_dto);
        let changed_files = live_session
            .as_ref()
            .map(|session| changed_files_dto(&session.changed_files))
            .unwrap_or_default();

        let fixable_id = fixable_verification_id(&timeline);
        let rejoin_cleanup_pending =
            agent.lane_path.is_some() && agent.solo_rejoined_branch.is_some();
        Ok(AgentSnapshotDto {
            agent: self.remote_agent_list_item(&agent, cx),
            project_name,
            interaction_mode: live_session
                .as_ref()
                .map(|session| interaction_mode_label(session.interaction_mode))
                .unwrap_or("default")
                .into(),
            timeline: timeline
                .iter()
                .filter_map(|item| {
                    timeline_item_dto(item, fixable_id.as_deref(), rejoin_cleanup_pending)
                })
                .collect(),
            pending_user_input,
            pending_approval,
            changed_files,
            ship: self.remote_ship_status.get(&agent_id).map(ship_state_dto),
        })
    }

    pub(super) fn remote_agent_list_item(&self, agent: &AgentRecord, cx: &App) -> AgentListItemDto {
        let session = self.agent_chats.read(cx).session(agent.id).cloned();
        let (status, started_running_at, last_activity_at, needs_attention) = session
            .map(|session| {
                (
                    chat_status_label(session.status).to_string(),
                    session.started_running_at,
                    session.last_activity_at,
                    session.pending_user_input.is_some()
                        || session.pending_approval.is_some()
                        || matches!(session.status, AgentChatStatus::PlanReady),
                )
            })
            .unwrap_or_else(|| {
                (
                    if agent.started_at.is_some() {
                        "idle".to_string()
                    } else {
                        "not_started".to_string()
                    },
                    None,
                    agent.updated_at,
                    false,
                )
            });
        AgentListItemDto {
            id: agent.id.to_string(),
            project_id: agent.project_id.0.to_string(),
            title: agent.title.clone(),
            backend: agent.provider_label().to_ascii_lowercase(),
            model: agent.model_label().to_string(),
            model_id: model_wire_value(agent.provider, agent.model, agent.external_model_id.as_deref()),
            effort: wire_value(agent.effort),
            access_mode: wire_value(agent.access_mode),
            status,
            started_running_at,
            last_activity_at,
            needs_attention,
            solo: agent.is_active_solo(),
            solo_branch: agent.solo_branch.clone(),
            origin: agent.origin.as_ref().map(agent_origin_dto),
        }
    }

    fn remote_agent_sync_states(
        &self,
        agent_ids: Vec<String>,
        cx: &App,
    ) -> RemoteResult<Vec<AgentSyncStateDto>> {
        let parsed_ids = agent_ids
            .into_iter()
            .map(|agent_id| parse_agent_id(&agent_id))
            .collect::<RemoteResult<Vec<_>>>()?;
        let agents = self.agents.read(cx);
        let chats = self.agent_chats.read(cx);
        Ok(parsed_ids
            .into_iter()
            .filter_map(|agent_id| {
                let agent = agents
                    .agent(agent_id)
                    .filter(|agent| !agent.hidden_doc_assistant)?;
                let session = chats.session(agent_id);
                let (status, last_activity_at, needs_attention, attention_reason) = session
                    .map(|session| {
                        let attention_reason = agent_sync_attention_reason(session);
                        (
                            chat_status_label(session.status).to_string(),
                            session.last_activity_at,
                            attention_reason.is_some(),
                            attention_reason,
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            if agent.started_at.is_some() {
                                "idle".to_string()
                            } else {
                                "not_started".to_string()
                            },
                            agent.updated_at,
                            false,
                            None,
                        )
                    });
                Some(AgentSyncStateDto {
                    agent_id: agent_id.to_string(),
                    status,
                    last_activity_at,
                    needs_attention,
                    attention_reason,
                })
            })
            .collect())
    }

    fn remote_completed_turn_context(
        &self,
        agent_id: Uuid,
        cx: &App,
    ) -> RemoteResult<RemoteCompletedTurnContext> {
        self.agents
            .read(cx)
            .agent(agent_id)
            .filter(|agent| !agent.hidden_doc_assistant)
            .ok_or_else(|| RemoteError::not_found("agent not found"))?;
        let session = self.agent_chats.read(cx).session(agent_id);
        let changed_files = session
            .map(|session| changed_files_dto(&session.changed_files))
            .unwrap_or_default();
        Ok(RemoteCompletedTurnContext {
            agent_id,
            idle: session.is_none_or(|session| matches!(session.status, AgentChatStatus::Idle)),
            changed_files,
        })
    }

    fn remote_generated_image_path(
        &self,
        agent_id: Uuid,
        requested: &str,
        cx: &App,
    ) -> RemoteResult<std::path::PathBuf> {
        let agent = self
            .agents
            .read(cx)
            .agent(agent_id)
            .cloned()
            .filter(|agent| !agent.hidden_doc_assistant)
            .ok_or_else(|| RemoteError::not_found("agent not found"))?;
        let live_session = self.agent_chats.read(cx).session(agent_id).cloned();
        let hydration = if live_session
            .as_ref()
            .is_none_or(|session| session.timeline.is_empty())
        {
            Self::load_chat_session_hydration(&agent)
        } else {
            None
        };
        let timeline = live_session
            .as_ref()
            .filter(|session| !session.timeline.is_empty())
            .map(|session| session.timeline.clone())
            .or_else(|| hydration.map(|hydration| hydration.timeline))
            .unwrap_or_default();
        let requested = std::path::Path::new(requested);
        let requested = requested
            .canonicalize()
            .map_err(|_| RemoteError::not_found("generated image is not available"))?;
        let remains_generated = requested.components().any(|component| {
            matches!(component, std::path::Component::Normal(value) if value == "generated_images")
        });
        if !remains_generated {
            return Err(RemoteError::not_found("generated image is not available"));
        }
        let advertised = timeline.iter().any(|item| match item {
            AgentChatTimelineItem::Message(AgentChatMessage::Assistant { text, .. }) => {
                message_image_dtos(text).iter().any(|image| {
                    std::path::Path::new(&image.path)
                        .canonicalize()
                        .is_ok_and(|path| path == requested)
                })
            }
            _ => false,
        });
        advertised
            .then_some(requested)
            .ok_or_else(|| RemoteError::not_found("generated image is not available"))
    }

    fn remote_create_agent(
        &mut self,
        mut request: crate::remote::dto::CreateAgentRequest,
        cx: &mut Context<Self>,
    ) -> RemoteResult<AgentSnapshotDto> {
        let expert_snapshot = request
            .bandmate_id
            .map(experts::snapshot)
            .transpose()
            .map_err(|e| RemoteError::conflict(e.to_string()))?;
        if let Some(snapshot) = &expert_snapshot {
            request.provider = Some(wire_value(snapshot.profile.provider));
            request.model = Some(snapshot.profile.codex_model.as_ref().map(|model| model.id.clone())
                .unwrap_or_else(|| wire_value(snapshot.profile.model)));
            request.effort = Some(wire_value(snapshot.profile.effort));
        }
        if !request.delegation_recipient_ids.is_empty()
            && !self.workspace.read(cx).beta_features.delegation
        {
            return Err(RemoteError::conflict(
                "Enable Band in Desktop Settings first",
            ));
        }
        let attachments =
            crate::remote::attachments::resolve(&request.attachment_ids, &request.device_id)?;
        let project_id = parse_project_id(&request.project_id)?;
        if let Some(origin) = request.origin.as_ref() {
            if let Some(existing) = self
                .agents
                .read(cx)
                .all_records()
                .into_iter()
                .find(|agent| {
                    agent.project_id == project_id && origin_matches(agent.origin.as_ref(), origin)
                })
            {
                return self.remote_agent_snapshot(existing.id, cx);
            }
        }
        let prompt = request.prompt.trim().to_string();
        if prompt.is_empty() {
            return Err(RemoteError::bad_request("prompt cannot be empty"));
        }
        let project = self
            .workspace
            .read(cx)
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .cloned()
            .ok_or_else(|| RemoteError::not_found("project not found"))?;
        let title = request
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                prompt
                    .lines()
                    .next()
                    .unwrap_or("New agent")
                    .chars()
                    .take(72)
                    .collect()
            });
        let title = if matches!(
            request.origin.as_ref(),
            Some(AgentOriginDto::PocketComet { .. })
        ) {
            let title = title.strip_prefix("PocketComet · ").unwrap_or(&title);
            if title.starts_with("Tumble · ") {
                title.to_string()
            } else {
                format!("Tumble · {title}")
            }
        } else {
            title
        };
        let defaults = self.workspace.read(cx).new_agent_defaults();
        let provider = request
            .provider
            .as_deref()
            .map(|value| parse_wire_value::<AgentKind>(value, "provider"))
            .transpose()?
            .unwrap_or(defaults.provider);
        if !provider.is_enabled() {
            return Err(RemoteError::bad_request("This provider is disabled"));
        }
        let external_model = if provider == AgentKind::OpenCode {
            let requested = request
                .model
                .as_deref()
                .or(defaults.external_model_id.as_deref())
                .ok_or_else(|| RemoteError::bad_request("choose an OpenCode model"))?;
            Some(
                self.workspace.read(cx).model_catalog.project(&project.path).open_code
                    .models
                    .iter()
                    .find(|model| model.id == requested)
                    .cloned()
                    .ok_or_else(|| RemoteError::bad_request("OpenCode model is not available"))?,
            )
        } else {
            None
        };
        let codex_model = if provider == AgentKind::Codex {
            let requested = request.model.as_deref().or_else(|| (defaults.provider == provider).then_some(defaults.external_model_id.as_deref()).flatten());
            requested.and_then(|id| self.workspace.read(cx).model_catalog.project(&project.path).codex.models.into_iter().find(|model| model.id == id))
                .or_else(|| expert_snapshot.as_ref().and_then(|snapshot| snapshot.profile.codex_model.clone()))
                .or_else(|| requested.filter(|id| defaults.provider == provider && defaults.external_model_id.as_deref() == Some(*id))
                    .map(|id| crate::state::codex::CodexModel {
                        id: id.to_string(), name: defaults.external_model_label.clone().unwrap_or_else(|| id.to_string()),
                        efforts: Vec::new(), default_effort: None, is_default: false,
                    }))
        } else { None };
        let gemini_model = if provider == AgentKind::Gemini {
            let requested = request.model.as_deref().or_else(|| (defaults.provider == provider).then_some(defaults.external_model_id.as_deref()).flatten());
            if let Some(id) = requested.filter(|id| *id != wire_value(AgentModel::GeminiDefault)) {
                Some(self.workspace.read(cx).model_catalog.gemini_model(&project.path, id)
                    .or_else(|| (defaults.provider == provider && defaults.external_model_id.as_deref() == Some(id)).then(|| crate::state::model_catalog::GeminiModel {
                        id: id.into(), name: defaults.external_model_label.clone().unwrap_or_else(|| id.into()), reported: false,
                    }))
                    .ok_or_else(|| RemoteError::bad_request("Google model is not available"))?)
            } else { None }
        } else { None };
        let model = if provider == AgentKind::Gemini {
            AgentModel::GeminiDefault
        } else if provider == AgentKind::OpenCode {
            AgentModel::OpenCode
        } else if codex_model.is_some() {
            AgentModel::CodexDefault
        } else {
            request
                .model
                .as_deref()
                .map(|value| parse_wire_value::<AgentModel>(value, "model"))
                .transpose()?
                .unwrap_or_else(|| {
                    if defaults.provider == provider {
                        defaults.model
                    } else {
                        AgentModel::default_for(provider)
                    }
                })
        };
        if !model.belongs_to(provider) {
            return Err(RemoteError::bad_request(
                "model does not belong to the selected provider",
            ));
        }
        let effort = request
            .effort
            .as_deref()
            .map(|value| parse_wire_value::<AgentEffort>(value, "effort"))
            .transpose()?
            .map(|effort| codex_model.as_ref().and_then(|model| model.normalize_effort(effort)).unwrap_or_else(|| model.normalize_effort(effort)))
            .unwrap_or_else(|| {
                if defaults.provider == provider {
                    model.normalize_effort(defaults.effort)
                } else {
                    model.default_effort()
                }
            });
        let access_mode = request
            .access_mode
            .as_deref()
            .map(|v| parse_wire_value::<AgentAccessMode>(v, "access mode"))
            .transpose()?
            .unwrap_or_else(|| {
                if request.device_permission == Some(DevicePermission::FullAccess) {
                    AgentAccessMode::FullAccess
                } else {
                    AgentAccessMode::AskForApproval
                }
            });
        if access_mode == AgentAccessMode::FullAccess
            && request.device_permission != Some(DevicePermission::FullAccess)
        {
            return Err(RemoteError::bad_request(
                "Full access requires Full access device permission",
            ));
        }
        let repository_paths = self
            .git_states
            .read(cx)
            .repositories(project.id)
            .into_iter()
            .filter_map(|git| {
                let git = git.read(cx);
                git.is_repo.then(|| git.repo_path.clone())
            })
            .collect::<Vec<_>>();
        let repository_path = resolve_remote_repository_path(
            &project.path,
            request.repository_path.as_deref(),
            &repository_paths,
            request.solo,
        )
        .map_err(RemoteError::bad_request)?;
        let agent_id = self.agents.update(cx, |agents, cx| {
            let agent_id = agents.create_agent(
                project.id,
                project.path.clone(),
                repository_path,
                title.clone(),
                prompt_with_attached_files(&prompt, &attachments),
                provider,
                AgentRuntimeKind::Chat,
                model,
                effort,
                access_mode,
                Vec::new(),
                None,
                Vec::new(),
                None,
                AgentStatus::InProgress,
                expert_snapshot,
                cx,
            );
            if let Some(model) = external_model.clone() {
                agents.update_external_model(agent_id, model.id, model.name, model.variants, cx);
            }
            if let Some(model) = &codex_model {
                agents.update_codex_model(agent_id, Some(model), effort, cx);
            }
            if let Some(model) = &gemini_model {
                agents.update_gemini_model(agent_id, Some(model.id.clone()), Some(model.name.clone()), cx);
            }
            if let Some(origin) = request.origin.clone().map(agent_origin) {
                agents.set_origin(agent_id, origin, cx);
            }
            agent_id
        });
        if request.solo {
            let branch = ide_core::lanes::solo_branch_name(&title, agent_id);
            self.agents.update(cx, |agents, cx| {
                agents.configure_solo(agent_id, branch, None, ide_core::LaneProfile::Full, cx);
            });
        }
        let mode = interaction_mode(request.interaction_mode);
        self.agent_chats.update(cx, |chats, cx| {
            let title = self
                .agents
                .read(cx)
                .agent(agent_id)
                .map(|agent| agent.title.clone())
                .unwrap_or_else(|| "Agent".into());
            chats.ensure_session(agent_id, title, cx).interaction_mode = mode;
                        chats.publish_change(agent_id, crate::state::agent_chat::ChatChangeCategories::CONTROLS, cx);
        });
        self.remote_agent_snapshot(agent_id, cx)
    }

    fn accept_remote_command_id(&mut self, _command_id: &str) -> bool {
        // Authentication middleware reserves IDs durably, scoped to the device.
        true
    }

    pub(super) fn remote_configuration_catalog(&self, cx: &App) -> ConfigurationCatalogDto {
        let defaults = self.workspace.read(cx).new_agent_defaults();
        let providers = AgentKind::ALL
            .into_iter()
            .filter(|provider| provider.is_visible_in_picker())
            .map(|provider| ProviderConfigurationDto {
                id: wire_value(provider),
                label: provider.label().to_string(),
                models: self.workspace.read(cx).model_choices(provider)
                    .into_iter()
                    .map(|choice| ModelConfigurationDto {
                        id: {
                            let selected = choice.selection();
                            model_wire_value(selected.provider, selected.model, selected.external_model_id.as_deref())
                        },
                        label: choice.menu_label(),
                        short_label: choice.label().to_string(),
                        efforts: choice
                            .efforts()
                            .into_iter()
                            .map(|effort| EffortConfigurationDto {
                                id: wire_value(effort),
                                label: effort.label().to_string(),
                                description: effort.menu_label().to_string(),
                            })
                            .collect(),
                    })
                    .collect(),
                access_modes: AgentAccessMode::ALL
                    .into_iter()
                    .map(|access_mode| AccessModeConfigurationDto {
                        id: wire_value(access_mode),
                        label: access_mode.label_for(provider).to_string(),
                        description: access_mode.description_for(provider).to_string(),
                    })
                    .collect(),
            })
            .collect::<Vec<_>>();
        ConfigurationCatalogDto {
            providers,
            defaults: AgentDefaultsDto {
                provider: wire_value(defaults.provider),
                model: model_wire_value(defaults.provider, defaults.model, defaults.external_model_id.as_deref()),
                effort: wire_value(defaults.effort),
                access_mode: wire_value(AgentAccessMode::FullAccess),
                solo: false,
            },
        }
    }
}

fn agent_origin_dto(origin: &AgentOrigin) -> AgentOriginDto {
    match origin {
        AgentOrigin::PocketComet {
            workspace_id,
            project_id,
            task_id,
            task_title,
        } => AgentOriginDto::PocketComet {
            workspace_id: workspace_id.clone(),
            project_id: project_id.clone(),
            task_id: task_id.clone(),
            task_title: task_title.clone(),
        },
        AgentOrigin::PocketCometChat {
            workspace_id,
            workspace_name,
            project_id,
            project_name,
            teammate_id,
            teammate_name,
            conversation_id,
            conversation_name,
            thread_id,
            thread_title,
        } => AgentOriginDto::PocketCometChat {
            workspace_id: workspace_id.clone(),
            workspace_name: workspace_name.clone(),
            project_id: project_id.clone(),
            project_name: project_name.clone(),
            teammate_id: teammate_id.clone(),
            teammate_name: teammate_name.clone(),
            conversation_id: conversation_id.clone(),
            conversation_name: conversation_name.clone(),
            thread_id: thread_id.clone(),
            thread_title: thread_title.clone(),
        },
    }
}

fn agent_origin(origin: AgentOriginDto) -> AgentOrigin {
    match origin {
        AgentOriginDto::PocketComet {
            workspace_id,
            project_id,
            task_id,
            task_title,
        } => AgentOrigin::PocketComet {
            workspace_id,
            project_id,
            task_id,
            task_title,
        },
        AgentOriginDto::PocketCometChat {
            workspace_id,
            workspace_name,
            project_id,
            project_name,
            teammate_id,
            teammate_name,
            conversation_id,
            conversation_name,
            thread_id,
            thread_title,
        } => AgentOrigin::PocketCometChat {
            workspace_id,
            workspace_name,
            project_id,
            project_name,
            teammate_id,
            teammate_name,
            conversation_id,
            conversation_name,
            thread_id,
            thread_title,
        },
    }
}

fn origin_matches(origin: Option<&AgentOrigin>, requested: &AgentOriginDto) -> bool {
    match (origin, requested) {
        (
            Some(AgentOrigin::PocketComet {
                workspace_id,
                task_id,
                ..
            }),
            AgentOriginDto::PocketComet {
                workspace_id: requested_workspace,
                task_id: requested_task,
                ..
            },
        ) => workspace_id == requested_workspace && task_id == requested_task,
        (
            Some(AgentOrigin::PocketCometChat {
                workspace_id,
                project_id,
                teammate_id,
                conversation_id,
                thread_id,
                ..
            }),
            AgentOriginDto::PocketCometChat {
                workspace_id: requested_workspace,
                project_id: requested_project,
                teammate_id: requested_teammate,
                conversation_id: requested_conversation,
                thread_id: requested_thread,
                ..
            },
        ) => {
            workspace_id == requested_workspace
                && project_id == requested_project
                && teammate_id == requested_teammate
                && conversation_id == requested_conversation
                && thread_id == requested_thread
        }
        _ => false,
    }
}

fn agent_sync_attention_reason(
    session: &crate::state::agent_chat::AgentChatSession,
) -> Option<String> {
    if let Some(pending) = session.pending_user_input.as_ref() {
        if let Some(question) = pending
            .questions
            .get(pending.question_index)
            .or_else(|| pending.questions.first())
        {
            let header = question.header.trim();
            let question = question.question.trim();
            return Some(match (header.is_empty(), question.is_empty()) {
                (false, false) => format!("{header}: {question}"),
                (false, true) => header.to_string(),
                (true, false) => question.to_string(),
                (true, true) => "Choro is waiting for your response.".to_string(),
            });
        }
        return Some("Choro is waiting for your response.".to_string());
    }
    if let Some(pending) = session.pending_approval.as_ref() {
        let title = pending.title.trim();
        let detail = pending.detail.as_deref().map(str::trim).unwrap_or_default();
        return Some(match (title.is_empty(), detail.is_empty()) {
            (false, false) => format!("{title}: {detail}"),
            (false, true) => title.to_string(),
            (true, false) => detail.to_string(),
            (true, true) => "Choro needs approval before it can continue.".to_string(),
        });
    }
    match session.status {
        AgentChatStatus::PlanReady => Some("A proposed plan is ready for your review in Choro.".into()),
        AgentChatStatus::Failed => {
            Some("Choro stopped before completing the task. Open Choro to inspect the failure and continue.".into())
        }
        _ => None,
    }
}

fn completed_turns_from_store(
    context: RemoteCompletedTurnContext,
    after_sequence: i64,
) -> RemoteResult<CompletedTurnsDto> {
    let messages = ide_core::local_store::LocalStore::open_default()
        .and_then(|store| store.load_chat_messages(context.agent_id))
        .map_err(|error| RemoteError::internal(format!("could not read agent turns: {error:#}")))?;
    let handoff = latest_completed_handoff(messages, after_sequence, context.idle);
    let latest_sequence = handoff
        .as_ref()
        .map_or(after_sequence, |message| message.sequence);
    let turns = handoff
        .into_iter()
        .map(|message| CompletedTurnDto {
            id: message
                .backend_message_id
                .clone()
                .unwrap_or_else(|| message.id.to_string()),
            sequence: message.sequence,
            response: message.text,
            completed_at: message.created_at,
            changed_files: context.changed_files.clone(),
        })
        .collect();
    Ok(CompletedTurnsDto {
        turns,
        latest_sequence,
    })
}

/// PocketComet is a task handoff surface, not a mirror of Choro's transcript.
/// Wait until the whole agent is idle, then return only the final assistant
/// response from the latest user-authored work cycle. Automatic maintenance
/// turns must not replace that result.
fn latest_completed_handoff(
    messages: Vec<ide_core::local_store::StoredChatMessage>,
    after_sequence: i64,
    agent_is_idle: bool,
) -> Option<ide_core::local_store::StoredChatMessage> {
    if !agent_is_idle {
        return None;
    }

    // A remotely created agent keeps its launch prompt on the agent record;
    // its durable chat-message history can therefore begin with assistant
    // output. Treat those leading responses as the implicit initial work cycle.
    let mut capture_assistant = true;
    let mut handoff = None;
    for message in messages {
        match message.role.as_str() {
            "user" => {
                capture_assistant = !is_internal_maintenance_turn(&message.text);
                if capture_assistant {
                    handoff = None;
                }
            }
            "assistant" if capture_assistant && !message.text.trim().is_empty() => {
                handoff = Some(message);
            }
            _ => {}
        }
    }

    handoff.filter(|message| message.sequence > after_sequence)
}

fn is_internal_maintenance_turn(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with(REVIEW_CHECKLIST_REQUEST_MARKER)
        || text.starts_with(super::agent_chat_brain::SUMMARY_REQUEST_MARKER)
        || text.starts_with(super::agent_chat_runtime::AGENT_CODE_REVIEW_REQUEST_MARKER)
        || text.starts_with(super::agent_chat_runtime::AGENT_VERIFY_REQUEST_MARKER)
        || text.starts_with(super::agent_chat_runtime::AGENT_VERIFY_DISMISS_MARKER)
        || text.starts_with(super::agent_chat_runtime::AGENT_REVERIFY_DISMISS_MARKER)
}

pub(super) fn hydrate_remote_agent_snapshot(
    mut snapshot: AgentSnapshotDto,
    agent: &AgentRecord,
    hydration: Option<AgentChatHydration>,
) -> AgentSnapshotDto {
    if !snapshot.timeline.is_empty() {
        return snapshot;
    }
    let Some(hydration) = hydration else {
        return snapshot;
    };
    let fixable_id = fixable_verification_id(&hydration.timeline);
    let rejoin_cleanup_pending = agent.lane_path.is_some() && agent.solo_rejoined_branch.is_some();
    snapshot.timeline = hydration
        .timeline
        .iter()
        .filter_map(|item| timeline_item_dto(item, fixable_id.as_deref(), rejoin_cleanup_pending))
        .collect();
    snapshot
}

fn wire_value<T: serde::Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn model_wire_value(provider: AgentKind, model: AgentModel, external_id: Option<&str>) -> String {
    external_id
        .filter(|_| {
            provider == AgentKind::OpenCode
                || (provider == AgentKind::Gemini && model == AgentModel::GeminiDefault)
                || (provider == AgentKind::Codex && model == AgentModel::CodexDefault)
        })
        .map(str::to_string)
        .unwrap_or_else(|| wire_value(model))
}

fn authorize_remote_agent_mode(
    permission: DevicePermission,
    access_mode: AgentAccessMode,
) -> RemoteResult<()> {
    match permission {
        DevicePermission::FullAccess => Ok(()),
        DevicePermission::Control if access_mode != AgentAccessMode::FullAccess => Ok(()),
        _ => Err(RemoteError {
            status: 403,
            message: "This device cannot control this agent. Full access agents require a device with Full access permission.".into(),
        }),
    }
}

/// Resolve the access mode for a remotely created agent.
///
/// Security-critical: a remote request that omits `access_mode` must never
/// silently escalate to `FullAccess`, which runs shell commands and edits files
/// with no approval prompt. `AgentAccessMode::default()` is `FullAccess`, so
/// relying on `unwrap_or_default()` here would let a Control-permission phone
/// obtain unattended execution simply by leaving the field out. An omitted mode
/// resolves to the most restrictive, approval-gated mode instead; escalating to
/// FullAccess still requires an explicit request, which the transport-layer
/// permission guards reject unless the device has FullAccess permission.
fn resolve_remote_access_mode(value: Option<&str>) -> RemoteResult<AgentAccessMode> {
    match value {
        Some(raw) => parse_wire_value::<AgentAccessMode>(raw, "access mode"),
        None => Ok(AgentAccessMode::AskForApproval),
    }
}

fn parse_wire_value<T: serde::de::DeserializeOwned>(value: &str, field: &str) -> RemoteResult<T> {
    serde_json::from_value(serde_json::Value::String(value.trim().to_string()))
        .map_err(|_| RemoteError::bad_request(format!("invalid {field}")))
}

fn synced_choro_document_dto(
    project_id: ProjectId,
    synced: crate::state::docs::SyncedChoroDocument,
) -> RemoteResult<ChoroDocumentDto> {
    let crate::state::docs::ChoroDocumentOrigin::PocketComet {
        workspace_id,
        project_id: pocketcomet_project_id,
        document_id,
    } = synced
        .document
        .origin
        .ok_or_else(|| RemoteError::internal("synced Choro document has no origin"))?;
    Ok(ChoroDocumentDto {
        project_id: project_id.0.to_string(),
        document_id,
        workspace_id,
        pocketcomet_project_id,
        title: synced.entry.title,
        blocks: synced.document.blocks,
        relative_path: synced.entry.relative_path.to_string_lossy().to_string(),
        revision: synced.revision,
    })
}

fn parse_project_id(value: &str) -> RemoteResult<ProjectId> {
    Uuid::parse_str(value)
        .map(ProjectId)
        .map_err(|_| RemoteError::bad_request("invalid project id"))
}

fn valid_pocketcomet_identity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 500
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(super) fn parse_agent_id(value: &str) -> RemoteResult<Uuid> {
    Uuid::parse_str(value).map_err(|_| RemoteError::bad_request("invalid agent id"))
}

fn interaction_mode(mode: InteractionModeDto) -> AgentInteractionMode {
    match mode {
        InteractionModeDto::Default => AgentInteractionMode::Default,
        InteractionModeDto::Plan => AgentInteractionMode::Plan,
    }
}

fn interaction_mode_label(mode: AgentInteractionMode) -> &'static str {
    match mode {
        AgentInteractionMode::Default => "default",
        AgentInteractionMode::Plan => "plan",
    }
}

fn chat_status_label(status: AgentChatStatus) -> &'static str {
    match status {
        AgentChatStatus::Idle => "idle",
        AgentChatStatus::Running => "running",
        AgentChatStatus::Cancelling => "cancelling",
        AgentChatStatus::WaitingForUser => "waiting_for_user",
        AgentChatStatus::PlanReady => "plan_ready",
        AgentChatStatus::Failed => "failed",
    }
}

/// The id of the one verification "Ask to fix" currently applies to: the
/// latest verification, only while the lifecycle is waiting on fixes and it
/// still has unmet items with no fix requested.
pub(super) fn fixable_verification_id(timeline: &[AgentChatTimelineItem]) -> Option<String> {
    if agent_chat_runtime::verification_lifecycle(timeline)
        != agent_chat_runtime::VerificationLifecycle::NeedsFix
    {
        return None;
    }
    for item in timeline.iter().rev() {
        if let AgentChatTimelineItem::Verification(verification) = item {
            return verification
                .has_pending_fixes()
                .then(|| verification.id.clone());
        }
    }
    None
}

fn ship_state_dto(status: &agent_panel::RemoteShipStatus) -> ShipStateDto {
    match status {
        agent_panel::RemoteShipStatus::Shipping { started_at } => ShipStateDto {
            state: "shipping".into(),
            message: None,
            started_at: *started_at,
        },
        agent_panel::RemoteShipStatus::Failed { message, at } => ShipStateDto {
            state: "failed".into(),
            message: Some(message.clone()),
            started_at: *at,
        },
    }
}

fn verification_status_wire(status: VerificationStatus) -> &'static str {
    match status {
        VerificationStatus::Met => "met",
        VerificationStatus::Unclear => "unclear",
        VerificationStatus::Missed => "missed",
    }
}

pub(super) fn timeline_item_dto(
    item: &AgentChatTimelineItem,
    fixable_verification_id: Option<&str>,
    rejoin_cleanup_pending: bool,
) -> Option<TimelineItemDto> {
    match item {
        // Visual answers render only in the desktop composer.
        AgentChatTimelineItem::DelegationGroup { .. }
        | AgentChatTimelineItem::VisualAnswer { .. } => None,
        AgentChatTimelineItem::Message(AgentChatMessage::User {
            text, created_at, ..
        }) => Some(TimelineItemDto::Message {
            role: "user".into(),
            text: text.clone(),
            created_at: *created_at,
            images: Vec::new(),
        }),
        AgentChatTimelineItem::Message(AgentChatMessage::Assistant {
            text, created_at, ..
        }) => Some(TimelineItemDto::Message {
            role: "assistant".into(),
            text: text.clone(),
            created_at: *created_at,
            images: message_image_dtos(text),
        }),
        AgentChatTimelineItem::Message(AgentChatMessage::Thought {
            text, created_at, ..
        }) => Some(TimelineItemDto::Message {
            role: "thought".into(),
            text: text.clone(),
            created_at: *created_at,
            images: Vec::new(),
        }),
        AgentChatTimelineItem::WorkLog(entry) => Some(TimelineItemDto::WorkLog {
            title: entry.title.clone(),
            detail: entry.detail.clone(),
            status: format!("{:?}", entry.status).to_ascii_lowercase(),
            count: entry.count.max(1),
            updated_at: entry.updated_at,
        }),
        AgentChatTimelineItem::FileChangeActivity(_) => None,
        AgentChatTimelineItem::PendingUserInput(_) => None,
        AgentChatTimelineItem::ProposedPlan(plan) => Some(TimelineItemDto::ProposedPlan {
            markdown: plan.markdown.clone(),
            implemented: plan.implemented_at.is_some(),
        }),
        AgentChatTimelineItem::CodeReview(review) => Some(TimelineItemDto::CodeReview {
            markdown: review.markdown.clone(),
        }),
        AgentChatTimelineItem::Verification(verification) => Some(TimelineItemDto::Verification {
            id: verification.id.clone(),
            markdown: verification.display_markdown(),
            met: verification.met_count(),
            total: verification.items.len(),
            fixable: fixable_verification_id == Some(verification.id.as_str()),
            items: verification
                .items
                .iter()
                .map(|item| VerificationItemDto {
                    status: verification_status_wire(item.status).to_string(),
                    title: item.title.clone(),
                    detail: item.detail.clone(),
                    fix_requested: item.fix_requested,
                })
                .collect(),
        }),
        AgentChatTimelineItem::ChangedFiles(summary) => {
            let files = changed_files_dto(summary);
            (!files.is_empty()).then(|| TimelineItemDto::ChangedFiles {
                files,
                observed_files: Vec::new(),
                turn_id: summary.turn_id.clone(),
                attribution_version: summary.attribution_version,
            })
        }
        AgentChatTimelineItem::ShipResult(result) => Some(TimelineItemDto::ShipResult {
            action: result.action.clone(),
            repository: result.repository.clone(),
            branch: result.branch.clone(),
            pr_base_branch: result.pr_base_branch.clone(),
            commit_sha: result.commit_sha.clone(),
            pr_url: result.pr_url.clone(),
            pr_title: result.pr_title.clone(),
            created_at: result.created_at,
        }),
        AgentChatTimelineItem::Rejoined(card) => {
            let (title, detail) = if rejoin_cleanup_pending {
                (
                    format!("Merged {} into {}", card.branch, card.base),
                    Some("Lane cleanup is incomplete".to_string()),
                )
            } else {
                (format!("Rejoined {} into {}", card.branch, card.base), None)
            };
            Some(TimelineItemDto::Notice {
                title,
                detail,
                created_at: card.created_at,
            })
        }
        AgentChatTimelineItem::RejoinConflict(card) => Some(TimelineItemDto::Notice {
            title: format!("Rejoin paused — conflicts with {}", card.target),
            detail: (!card.files.is_empty()).then(|| card.files.join(", ")),
            created_at: card.created_at,
        }),
        AgentChatTimelineItem::Memorized(card) => Some(TimelineItemDto::Notice {
            title: "Memorized".to_string(),
            detail: Some(card.text.clone()),
            created_at: card.created_at,
        }),
        // Desktop-only for now: the proposal card needs accept/dismiss
        // actions the remote protocol doesn't carry yet.
        AgentChatTimelineItem::MemoryProposal(_) => None,
        AgentChatTimelineItem::OrbitUpdate(card) => Some(TimelineItemDto::Notice {
            title: if card.undone {
                format!("Orbit update undone · {}", card.module_name)
            } else {
                format!("Orbit updated · {}", card.module_name)
            },
            detail: Some(format!(
                "{} added · {} updated · {} removed",
                card.inserted, card.updated, card.deleted
            )),
            created_at: card.created_at,
        }),
        AgentChatTimelineItem::ReviewChecklist(_) => None,
        AgentChatTimelineItem::AgentSummary(card) => Some(TimelineItemDto::Notice {
            title: "Agent summary".to_string(),
            detail: Some(card.summary_text.clone()),
            created_at: card.updated_at,
        }),
        AgentChatTimelineItem::AgentMessage(card) => Some(TimelineItemDto::Notice {
            title: format!("From {}", card.source_title),
            detail: Some(card.text.clone()),
            created_at: card.created_at,
        }),
    }
}

fn message_image_dtos(text: &str) -> Vec<MessageImageDto> {
    text.lines()
        .filter_map(markdown_generated_image)
        .map(|(alt, path)| MessageImageDto {
            path: path.to_string_lossy().to_string(),
            alt,
        })
        .collect()
}

fn markdown_generated_image(line: &str) -> Option<(String, std::path::PathBuf)> {
    let line = line.trim();
    let after_open = line.strip_prefix("![")?;
    let alt_end = after_open.find(']')?;
    let alt = after_open[..alt_end].trim();
    let raw_target = after_open[alt_end + 1..]
        .strip_prefix('(')?
        .strip_suffix(')')?
        .trim();
    let target = raw_target.strip_prefix("file://").unwrap_or(raw_target);
    let path = std::path::PathBuf::from(target);
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let supported = matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff"
    );
    let generated = path.components().any(|component| {
        matches!(component, std::path::Component::Normal(value) if value == "generated_images")
    });
    (path.is_absolute() && path.is_file() && supported && generated).then(|| {
        (
            if alt.is_empty() {
                "Generated image".to_string()
            } else {
                alt.to_string()
            },
            path,
        )
    })
}

fn encode_generated_image_preview(path: &std::path::Path) -> RemoteResult<Vec<u8>> {
    const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_SOURCE_PIXELS: u64 = 64 * 1024 * 1024;
    const PREVIEW_EDGE: u32 = 1_600;

    let metadata = std::fs::metadata(path)
        .map_err(|_| RemoteError::not_found("generated image is not available"))?;
    if metadata.len() > MAX_SOURCE_BYTES {
        return Err(RemoteError::bad_request(
            "generated image is too large to preview",
        ));
    }
    let dimensions = image::ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .map_err(|_| RemoteError::bad_request("generated image format is invalid"))?
        .into_dimensions()
        .map_err(|_| RemoteError::bad_request("generated image could not be decoded"))?;
    if u64::from(dimensions.0) * u64::from(dimensions.1) > MAX_SOURCE_PIXELS {
        return Err(RemoteError::bad_request(
            "generated image dimensions are too large",
        ));
    }
    let image = image::ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .map_err(|_| RemoteError::bad_request("generated image format is invalid"))?
        .decode()
        .map_err(|_| RemoteError::bad_request("generated image could not be decoded"))?;
    let preview = image.resize(
        PREVIEW_EDGE,
        PREVIEW_EDGE,
        image::imageops::FilterType::Lanczos3,
    );
    let rgb = preview.to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82)
        .encode(
            &rgb,
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|_| RemoteError::internal("generated image preview could not be encoded"))?;
    Ok(jpeg)
}

/// Select only a receipt that attributes the requested path to this conversation.
/// Historical cards remain inspectable after a later edit or revert.
fn conversation_diff_snapshot(
    repo: &std::path::Path,
    summary: &crate::state::agent_chat::ChangedFilesSummary,
    timeline: &[AgentChatTimelineItem],
    query: &str,
) -> Option<Option<Uuid>> {
    let target = normalize_remote_diff_path(repo, std::path::Path::new(query));
    timeline
        .iter()
        .rev()
        .filter_map(|item| match item {
            AgentChatTimelineItem::ChangedFiles(receipt) => Some(receipt),
            _ => None,
        })
        .chain(std::iter::once(summary))
        .find(|receipt| {
            receipt
                .conversation_files()
                .any(|file| normalize_remote_diff_path(repo, &file.path) == target)
        })
        .map(|receipt| receipt.snapshot_id)
}

/// Prefer the conversation's saved diff over later changes in the shared tree.
pub(super) fn compute_remote_file_diff(
    repo: &std::path::Path,
    snapshot_id: Option<Uuid>,
    query: &str,
) -> RemoteResult<FileDiffDto> {
    let normalized_query = normalize_remote_diff_path(repo, std::path::Path::new(query));
    if let Some(snapshot_id) = snapshot_id {
        if let Ok(store) = ide_core::local_store::LocalStore::open_default() {
            if let Ok(Some(snapshot)) = store.load_agent_diff_snapshot(snapshot_id) {
                if let Some(file) = snapshot
                    .files
                    .into_iter()
                    .find(|file| normalize_remote_diff_path(repo, &file.path) == normalized_query)
                {
                    return Ok(file_diff_dto(&normalized_query, &file.diff, "snapshot"));
                }
            }
        }
    }
    if let Ok(diffs) = ide_core::git::workspace_worktree_diffs(repo) {
        if let Some(diff) = diffs
            .into_iter()
            .find(|diff| normalize_remote_diff_path(repo, &diff.path) == normalized_query)
        {
            return Ok(file_diff_dto(&normalized_query, &diff, "worktree"));
        }
    }
    Err(RemoteError::not_found("no diff available for this file"))
}

pub(super) fn file_diff_dto(
    path: &std::path::Path,
    diff: &ide_core::git::FileDiff,
    source: &str,
) -> FileDiffDto {
    use ide_core::git::LineOrigin;
    let mut additions = 0;
    let mut deletions = 0;
    let hunks = diff
        .hunks
        .iter()
        .map(|hunk| DiffHunkDto {
            header: hunk.header.clone(),
            lines: hunk
                .lines
                .iter()
                .map(|line| {
                    match line.origin {
                        LineOrigin::Add => additions += 1,
                        LineOrigin::Remove => deletions += 1,
                        LineOrigin::Context => {}
                    }
                    DiffLineDto {
                        origin: match line.origin {
                            LineOrigin::Add => "add",
                            LineOrigin::Remove => "remove",
                            LineOrigin::Context => "context",
                        }
                        .to_string(),
                        old_no: line.old_no,
                        new_no: line.new_no,
                        text: line.text.trim_end_matches('\n').to_string(),
                    }
                })
                .collect(),
        })
        .collect();
    FileDiffDto {
        path: path.to_string_lossy().to_string(),
        is_binary: diff.is_binary,
        source: source.to_string(),
        additions,
        deletions,
        hunks,
    }
}

/// Repo-relative, separator-normalized form used to match a phone-supplied
/// path against diff paths regardless of absolute/relative origin.
pub(super) fn normalize_remote_diff_path(
    repo: &std::path::Path,
    path: &std::path::Path,
) -> std::path::PathBuf {
    let relative = if path.is_absolute() {
        path.strip_prefix(repo).unwrap_or(path)
    } else {
        path
    };
    relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(value) => Some(std::path::PathBuf::from(value)),
            _ => None,
        })
        .fold(std::path::PathBuf::new(), |mut acc, component| {
            acc.push(component);
            acc
        })
}

fn resolve_remote_repository_path(
    project_path: &std::path::Path,
    requested: Option<&str>,
    repository_paths: &[std::path::PathBuf],
    solo: bool,
) -> Result<Option<std::path::PathBuf>, String> {
    if let Some(requested) = requested {
        let requested = requested.trim();
        if requested.is_empty() {
            return Err("repository_path cannot be empty".into());
        }
        let requested = std::path::PathBuf::from(requested);
        let candidate = if requested.is_absolute() {
            requested
        } else {
            project_path.join(requested)
        };
        return repository_paths
            .iter()
            .find(|repository| **repository == candidate)
            .cloned()
            .map(Some)
            .ok_or_else(|| {
                "repository_path must identify a discovered Git repository inside the project"
                    .to_string()
            });
    }

    if !solo {
        return Ok(None);
    }
    match repository_paths {
        [] => Err("Solo needs a Git repository with at least one commit".into()),
        [repository] => Ok(Some(repository.clone())),
        _ => Err("repository_path is required for Solo in a multi-repository project".into()),
    }
}

fn changed_files_dto(
    summary: &crate::state::agent_chat::ChangedFilesSummary,
) -> Vec<ChangedFileDto> {
    summary
        .conversation_files()
        .map(|file| ChangedFileDto {
            path: file.path.to_string_lossy().to_string(),
            additions: file.additions,
            deletions: file.deletions,
        })
        .collect()
}

fn pending_input_dto(pending: &crate::state::agent_chat::PendingUserInput) -> PendingUserInputDto {
    PendingUserInputDto {
        request_id: pending.request_id.clone(),
        question_index: pending.question_index,
        questions: pending
            .questions
            .iter()
            .map(|question| PendingQuestionDto {
                id: question.id.clone(),
                header: question.header.clone(),
                question: question.question.clone(),
                options: question
                    .options
                    .iter()
                    .map(|option| PendingOptionDto {
                        label: option.label.clone(),
                        description: option.description.clone(),
                    })
                    .collect(),
                multi_select: question.multi_select,
            })
            .collect(),
    }
}

fn pending_approval_dto(pending: &crate::state::agent_chat::PendingApproval) -> PendingApprovalDto {
    PendingApprovalDto {
        request_id: pending.request_id.clone(),
        kind: pending.kind.wire_name().to_string(),
        title: pending.title.clone(),
        detail: pending.detail.clone(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_model_ids_match_remote_catalog_selections_and_saved_defaults() {
        use super::*;
        assert_eq!(model_wire_value(AgentKind::Gemini, AgentModel::GeminiDefault, Some("future-google")), "future-google");
        assert_eq!(
            model_wire_value(
                AgentKind::Codex,
                AgentModel::CodexDefault,
                Some("future-codex")
            ),
            "future-codex"
        );
        assert_eq!(
            model_wire_value(AgentKind::Codex, AgentModel::CodexDefault, None),
            wire_value(AgentModel::CodexDefault)
        );
        assert_eq!(
            model_wire_value(
                AgentKind::OpenCode,
                AgentModel::OpenCode,
                Some("provider/model")
            ),
            "provider/model"
        );
        assert_eq!(
            model_wire_value(
                AgentKind::Claude,
                AgentModel::ClaudeFable52,
                Some("stale-id")
            ),
            wire_value(AgentModel::ClaudeFable52)
        );
        assert_eq!(
            model_wire_value(
                AgentKind::Codex,
                AgentModel::CodexGpt62Sol,
                Some("stale-id")
            ),
            wire_value(AgentModel::CodexGpt62Sol)
        );
    }

    use super::*;

    #[test]
    fn remote_conversation_files_do_not_expose_shared_folder_observations() {
        use crate::state::agent_chat::{ChangedFilesSummary, FileChangeStat};
        let mut summary = ChangedFilesSummary::attributed(
            "turn",
            vec![FileChangeStat::new("ours.rs", 3, 1)],
            vec![FileChangeStat::new("other-agent.rs", 99, 0)],
        );
        assert_eq!(
            conversation_diff_snapshot(
                std::path::Path::new("/repo"),
                &summary,
                &[],
                "other-agent.rs"
            ),
            None
        );
        assert_eq!(
            conversation_diff_snapshot(std::path::Path::new("/repo"), &summary, &[], "ours.rs"),
            Some(None)
        );
        let files = changed_files_dto(&summary);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "ours.rs");
        let item = timeline_item_dto(
            &AgentChatTimelineItem::ChangedFiles(summary.clone()),
            None,
            false,
        )
        .unwrap();
        let TimelineItemDto::ChangedFiles {
            files,
            observed_files,
            ..
        } = item
        else {
            panic!("expected changed files")
        };
        assert_eq!(files.len(), 1);
        assert!(observed_files.is_empty());
        summary.files.clear();
        assert!(
            timeline_item_dto(&AgentChatTimelineItem::ChangedFiles(summary), None, false).is_none()
        );
    }

    fn stored_message(
        role: &str,
        text: &str,
        sequence: i64,
    ) -> ide_core::local_store::StoredChatMessage {
        ide_core::local_store::StoredChatMessage {
            id: Uuid::from_u128(sequence as u128 + 1),
            agent_id: Uuid::nil(),
            role: role.into(),
            text: text.into(),
            sequence,
            created_at: sequence as u64 + 100,
            backend_message_id: Some(format!("message-{sequence}")),
        }
    }

    #[test]
    fn invalid_ids_are_bad_requests() {
        assert_eq!(parse_agent_id("not-a-uuid").unwrap_err().status, 400);
        assert_eq!(parse_project_id("not-a-uuid").unwrap_err().status, 400);
    }

    #[test]
    fn pocketcomet_chat_dedupe_is_scoped_to_its_thread_and_project() {
        let stored = AgentOrigin::PocketCometChat {
            workspace_id: "workspace-1".into(),
            workspace_name: "Acme".into(),
            project_id: "project-1".into(),
            project_name: "Launch".into(),
            teammate_id: "agent-1".into(),
            teammate_name: "Choro".into(),
            conversation_id: "conversation-1".into(),
            conversation_name: "#product".into(),
            thread_id: "thread-1".into(),
            thread_title: "First title".into(),
        };
        let same_thread = AgentOriginDto::PocketCometChat {
            workspace_id: "workspace-1".into(),
            workspace_name: "Renamed workspace".into(),
            project_id: "project-1".into(),
            project_name: "Renamed project".into(),
            teammate_id: "agent-1".into(),
            teammate_name: "Choro".into(),
            conversation_id: "conversation-1".into(),
            conversation_name: "#renamed".into(),
            thread_id: "thread-1".into(),
            thread_title: "Updated title".into(),
        };
        let other_thread = AgentOriginDto::PocketCometChat {
            workspace_id: "workspace-1".into(),
            workspace_name: "Renamed workspace".into(),
            project_id: "project-1".into(),
            project_name: "Renamed project".into(),
            teammate_id: "agent-1".into(),
            teammate_name: "Choro".into(),
            conversation_id: "conversation-1".into(),
            conversation_name: "#renamed".into(),
            thread_id: "thread-2".into(),
            thread_title: "Updated title".into(),
        };
        let other_teammate = AgentOriginDto::PocketCometChat {
            workspace_id: "workspace-1".into(),
            workspace_name: "Renamed workspace".into(),
            project_id: "project-1".into(),
            project_name: "Renamed project".into(),
            teammate_id: "agent-2".into(),
            teammate_name: "Architecture Choro".into(),
            conversation_id: "conversation-1".into(),
            conversation_name: "#renamed".into(),
            thread_id: "thread-1".into(),
            thread_title: "Updated title".into(),
        };

        assert!(origin_matches(Some(&stored), &same_thread));
        assert!(!origin_matches(Some(&stored), &other_thread));
        assert!(!origin_matches(Some(&stored), &other_teammate));
    }

    #[test]
    fn completed_handoff_waits_for_idle_and_keeps_only_the_final_response() {
        let messages = vec![
            stored_message("user", "Build the feature", 0),
            stored_message("assistant", "I am inspecting the project.", 1),
            stored_message("assistant", "Implemented and verified the feature.", 2),
        ];

        assert!(latest_completed_handoff(messages.clone(), -1, false).is_none());
        assert_eq!(
            latest_completed_handoff(messages, -1, true).unwrap().text,
            "Implemented and verified the feature."
        );
    }

    #[test]
    fn completed_handoff_supports_remote_agents_without_a_persisted_user_message() {
        let messages = vec![
            stored_message("assistant", "I am inspecting the project.", 0),
            stored_message("assistant", "Implemented and verified the feature.", 1),
        ];

        assert!(latest_completed_handoff(messages.clone(), -1, false).is_none());
        assert_eq!(
            latest_completed_handoff(messages, -1, true).unwrap().text,
            "Implemented and verified the feature."
        );
    }

    #[test]
    fn dedicated_pocketcomet_update_replaces_the_ordinary_final_message() {
        let messages = vec![
            stored_message("assistant", "Implemented the feature.", 0),
            stored_message(
                "user",
                "<!-- choro:review-checklist -->\nInspect the implementation.",
                1,
            ),
            stored_message("assistant", "The review checklist is ready.", 2),
            stored_message(
                "user",
                super::agent_chat_runtime::POCKETCOMET_HANDOFF_REQUEST_MARKER,
                3,
            ),
            stored_message(
                "assistant",
                "The feature was implemented and verified.\n\nWhat changed:\n- Added the task handoff.\n\nVerification: Focused tests passed.",
                4,
            ),
        ];

        assert_eq!(
            latest_completed_handoff(messages, -1, true)
                .unwrap()
                .sequence,
            4
        );
    }

    #[test]
    fn completed_handoff_ignores_internal_review_chatter_and_honors_the_cursor() {
        let messages = vec![
            stored_message("user", "Build the feature", 0),
            stored_message("assistant", "Implemented and verified the feature.", 1),
            stored_message(
                "user",
                "<!-- choro:review-checklist -->\nInspect the implementation.",
                2,
            ),
            stored_message("assistant", "I am running the review gate.", 3),
        ];

        assert_eq!(
            latest_completed_handoff(messages.clone(), -1, true)
                .unwrap()
                .sequence,
            1
        );
        assert!(latest_completed_handoff(messages, 1, true).is_none());
    }

    #[test]
    fn completed_handoff_ignores_maintenance_after_the_pocketcomet_update() {
        let messages = vec![
            stored_message(
                "user",
                super::agent_chat_runtime::POCKETCOMET_HANDOFF_REQUEST_MARKER,
                0,
            ),
            stored_message("assistant", "Implemented and verified the feature.", 1),
            stored_message("user", super::agent_chat_brain::SUMMARY_REQUEST_MARKER, 2),
            stored_message("assistant", "The Brain summary was saved.", 3),
            stored_message(
                "user",
                super::agent_chat_runtime::AGENT_VERIFY_REQUEST_MARKER,
                4,
            ),
            stored_message(
                "assistant",
                "<verification>Everything passed.</verification>",
                5,
            ),
        ];

        let handoff = latest_completed_handoff(messages, -1, true).unwrap();
        assert_eq!(handoff.sequence, 1);
        assert_eq!(handoff.text, "Implemented and verified the feature.");
    }

    #[test]
    fn generated_image_markdown_only_advertises_existing_generated_rasters() {
        let root = std::env::temp_dir().join(format!("choro-remote-image-{}", Uuid::new_v4()));
        let generated = root.join("generated_images");
        std::fs::create_dir_all(&generated).unwrap();
        let image_path = generated.join("result.png");
        image::RgbImage::new(8, 6)
            .save_with_format(&image_path, image::ImageFormat::Png)
            .unwrap();
        let text = format!("Generated image:\n\n![A result]({})", image_path.display());
        let images = message_image_dtos(&text);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].alt, "A result");
        assert_eq!(images[0].path, image_path.to_string_lossy());
        assert!(message_image_dtos("![Nope](/etc/passwd)").is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn generated_image_preview_is_bounded_jpeg() {
        let root = std::env::temp_dir().join(format!("choro-remote-preview-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let image_path = root.join("source.png");
        image::RgbImage::new(2_000, 1_000)
            .save_with_format(&image_path, image::ImageFormat::Png)
            .unwrap();
        let bytes = encode_generated_image_preview(&image_path).unwrap();
        let decoded =
            image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1_600, 800));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remote_agent_control_requires_permission_for_the_current_agent_mode() {
        for mode in AgentAccessMode::ALL {
            assert_eq!(
                authorize_remote_agent_mode(DevicePermission::ViewOnly, mode)
                    .unwrap_err()
                    .status,
                403,
            );
            assert!(authorize_remote_agent_mode(DevicePermission::FullAccess, mode).is_ok());
            let control = authorize_remote_agent_mode(DevicePermission::Control, mode);
            if mode == AgentAccessMode::FullAccess {
                assert_eq!(control.unwrap_err().status, 403);
            } else {
                assert!(control.is_ok());
            }
        }
    }

    #[test]
    fn omitted_remote_access_mode_never_escalates_to_full_access() {
        // A remote request that leaves out access_mode must not become a
        // no-approval FullAccess agent (unattended RCE). It resolves to the
        // most restrictive, approval-gated mode.
        assert_eq!(
            resolve_remote_access_mode(None).unwrap(),
            AgentAccessMode::AskForApproval,
        );
        assert_ne!(
            resolve_remote_access_mode(None).unwrap(),
            AgentAccessMode::FullAccess,
        );
    }

    #[test]
    fn explicit_remote_access_modes_are_preserved() {
        assert_eq!(
            resolve_remote_access_mode(Some("ask_for_approval")).unwrap(),
            AgentAccessMode::AskForApproval,
        );
        assert_eq!(
            resolve_remote_access_mode(Some("auto_accept_edits")).unwrap(),
            AgentAccessMode::AutoAcceptEdits,
        );
        assert_eq!(
            resolve_remote_access_mode(Some("full_access")).unwrap(),
            AgentAccessMode::FullAccess,
        );
    }

    #[test]
    fn invalid_remote_access_mode_is_a_bad_request() {
        assert_eq!(
            resolve_remote_access_mode(Some("root")).unwrap_err().status,
            400,
        );
    }

    #[test]
    fn remote_solo_requires_repository_when_project_has_many() {
        let project = std::path::Path::new("/workspace");
        let repositories = vec![project.join("backend"), project.join("frontend")];
        assert!(resolve_remote_repository_path(project, None, &repositories, true).is_err());
        assert_eq!(
            resolve_remote_repository_path(project, Some("frontend"), &repositories, true).unwrap(),
            Some(project.join("frontend")),
        );
    }

    #[test]
    fn remote_workspace_and_single_repo_solo_defaults_are_deterministic() {
        let project = std::path::Path::new("/workspace");
        let repositories = vec![project.join("frontend")];
        assert_eq!(
            resolve_remote_repository_path(project, None, &repositories, false).unwrap(),
            None,
        );
        assert_eq!(
            resolve_remote_repository_path(project, None, &repositories, true).unwrap(),
            Some(project.join("frontend")),
        );
    }
}
