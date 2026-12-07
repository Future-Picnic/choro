use super::agent_naming::{implementation_agent_title, initial_agent_title};
use super::*;

fn stash_new_agent_draft(
    active: &mut Option<NewAgentComposer>,
    drafts: &mut HashMap<ProjectId, NewAgentComposer>,
) {
    if let Some(composer) = active.take() {
        drafts.insert(composer.project, composer);
    }
}

fn find_new_agent_draft<'a>(
    active: &'a mut Option<NewAgentComposer>,
    drafts: &'a mut HashMap<ProjectId, NewAgentComposer>,
    project: ProjectId,
    composer_id: Uuid,
) -> Option<&'a mut NewAgentComposer> {
    active
        .as_mut()
        .filter(|composer| composer.project == project && composer.id == composer_id)
        .or_else(|| {
            drafts.get_mut(&project).filter(|composer| composer.id == composer_id)
        })
}

fn clear_new_agent_draft(
    active: &mut Option<NewAgentComposer>,
    drafts: &mut HashMap<ProjectId, NewAgentComposer>,
    project: ProjectId,
    composer_id: Uuid,
) {
    if active.as_ref().is_some_and(|composer| composer.id == composer_id) {
        *active = None;
    }
    if drafts.get(&project).is_some_and(|composer| composer.id == composer_id) {
        drafts.remove(&project);
    }
}

impl NewAgentComposer {
    fn new(
        project: ProjectId,
        repository_path: Option<PathBuf>,
        prompt: Entity<InputState>,
        agent_defaults: ide_core::config::NewAgentDefaults,
    ) -> Self {
        let default_provider = agent_defaults.provider;
        let default_model = agent_defaults.model;
        Self {
            id: Uuid::new_v4(),
            project,
            repository_path,
            prompt,
            provider: default_provider,
            runtime: AgentRuntimeKind::Chat,
            interaction_mode: AgentInteractionMode::Default,
            model: default_model,
            external_model_id: agent_defaults.external_model_id,
            external_model_label: agent_defaults.external_model_label,
            external_model_variants: Vec::new(),
            effort: agent_defaults.effort,
            access_mode: AgentAccessMode::FullAccess,
            linked_docs: Vec::new(),
            selected_command: None,
            expert_snapshot: None,
            solo: false,
            lane_profile: ide_core::LaneProfile::Full,
            solo_base: None,
            preview_armed: false,
            preview_suggestion_dismissed: false,
            selected_mentions: Vec::new(),
            attached_files: Vec::new(),
            attachment_pastes_pending: PendingAttachmentPastes::default(),
            suggested_title: None,
            source_doc: None,
            linked_tasks: Vec::new(),
            source_task: None,
            implementation_target: None,
            studio_attachment_error: None,
            starting: false,
            error: None,
            slash_selection: 0,
            slash_dismissed_query: None,
            doc_mention_selected: 0,
            doc_mention_dismissed_query: None,
            file_mention_selected: 0,
            file_mention_dismissed_query: None,
            project_mention_selected: 0,
            project_mention_dismissed_query: None,
        }
    }
}

impl CenterArea {
    pub(super) fn stash_new_agent_composer(&mut self) {
        stash_new_agent_draft(&mut self.new_agent_composer, &mut self.new_agent_drafts);
    }

    pub fn open_agent(&mut self, agent_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.open_agent_with_acknowledgment(agent_id, true, window, cx);
    }

    /// Opens a conversation for an external route (GitHub Actions) whose own
    /// acknowledgment is separate. The conversation's notices stay unread.
    pub(crate) fn open_agent_without_acknowledgment(
        &mut self,
        agent_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Becoming the visible conversation must not auto-clear its coding notice.
        if let Some((project, _)) = self.active_project(cx) {
            crate::notifications::preserve_agent_attention_for_actions(project, agent_id);
        }
        self.open_agent_with_acknowledgment(agent_id, false, window, cx);
    }

    fn open_agent_with_acknowledgment(
        &mut self,
        agent_id: Uuid,
        acknowledge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((project, _)) = self.active_project(cx) else {
            return;
        };
        self.stash_new_agent_composer();
        self.agents
            .update(cx, |agents, cx| agents.select(project, agent_id, cx));
        if acknowledge {
            crate::notifications::acknowledge_agent(project, agent_id);
        }
        self.agent_detail_tabs
            .insert(agent_id, AgentDetailTab::Terminal);
        // Opening an agent is a content selection. Keep the user's current
        // Agents sidebar tool (for example, Board) unchanged.
        self.set_view_mode(CenterMode::Agents, cx);
        let opened_chat = self
            .agents
            .read(cx)
            .agent(agent_id)
            .is_some_and(|agent| agent.runtime == AgentRuntimeKind::Chat);
        if opened_chat {
            let opened_chat_session_id = self.agents.read(cx).agent(agent_id).and_then(|agent| {
                self.agent_chats
                    .read(cx)
                    .session(agent_id)
                    .and_then(|session| {
                        session
                            .chat_session_id
                            .clone()
                            .or_else(|| session.cli_session_id.clone())
                    })
                    .or_else(|| {
                        agent
                            .chat_session_id
                            .clone()
                            .or_else(|| agent.cli_session_id.clone())
                    })
            });
            if let Some(session_id) = opened_chat_session_id.filter(|_| acknowledge) {
                self.terminals.update(cx, |manager, cx| {
                    manager.acknowledge_attention(&session_id, cx)
                });
            }
            cx.notify();
            return;
        }
        if let Some(id) = self
            .terminals
            .read(cx)
            .agent_record_terminal(project, agent_id)
        {
            self.focus_agent_terminal(project, id, window, cx);
            return;
        }
        cx.notify();
    }

    pub fn open_new_agent_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = {
            let workspace = self.workspace.read(cx);
            workspace
                .active
                .or_else(|| workspace.projects.first().map(|project| project.id))
        };
        let Some(project) = project else {
            return;
        };
        self.open_new_agent_composer_for_project(project, window, cx);
        if crate::ui::onboarding::expects_first_agent(project, cx) {
            let prompt = crate::onboarding::manifest().first_agent.prompt.clone();
            if let Some(composer) = self.new_agent_composer.as_mut() {
                composer.prompt.update(cx, |input, cx| {
                    input.set_value(prompt.clone(), window, cx);
                    input.set_cursor_position(
                        input_position_for_byte_offset(&prompt, prompt.len()),
                        window,
                        cx,
                    );
                    input.focus(window, cx);
                });
                composer.interaction_mode = AgentInteractionMode::Default;
                composer.error = None;
            }
            crate::ui::onboarding::emit_for_project(
                project,
                crate::ui::onboarding::OnboardingEvent::NewAgentOpened,
                cx,
            );
            cx.notify();
        }
    }

    pub fn open_new_agent_composer_for_project(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_by_id(project, cx).is_none() {
            return;
        }
        let agent_defaults = self.workspace.read(cx).new_agent_defaults();
        self.workspace
            .update(cx, |workspace, cx| workspace.set_active(project, cx));
        self.stash_new_agent_composer();
        if let Some(composer) = self.new_agent_drafts.remove(&project) {
            self.new_agent_composer = Some(composer);
            self.focus_new_agent_composer(window, cx);
            return;
        }
        let prompt = cx.new(|cx| {
            InputState::new(window, cx)
                .auto_grow(4, 8)
                .placeholder("Do anything — / skills, @ files & folders, @@ docs, ## projects")
        });
        // Keep the doc-mention picker live as the prompt is edited: re-render on
        // every change and reset the highlight/dismissal so a narrowing query
        // always starts at the top and a dismissed picker reopens.
        cx.subscribe(&prompt, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(composer) = this
                    .new_agent_composer
                    .as_mut()
                    .filter(|composer| composer.prompt.entity_id() == input.entity_id())
                {
                    composer.slash_selection = 0;
                    composer.project_mention_selected = 0;
                    composer.doc_mention_selected = 0;
                    composer.doc_mention_dismissed_query = None;
                    composer.file_mention_selected = 0;
                    composer.file_mention_dismissed_query = None;
                    let value = composer.prompt.read(cx).value().to_string();
                    let active_query = agent_chat_slash_query(&value).map(|query| query.query);
                    if composer.slash_dismissed_query.as_ref() != active_query.as_ref() {
                        composer.slash_dismissed_query = None;
                    }
                    let project_query = active_composer_project_mention(&composer.prompt.read(cx))
                        .map(|mention| mention.query);
                    if composer.project_mention_dismissed_query.as_ref() != project_query.as_ref() {
                        composer.project_mention_dismissed_query = None;
                    }
                    if composer.selected_command.as_ref().is_some_and(|command| {
                        !command.is_choro_riff()
                            && !command.is_orbit()
                            && !value.trim_start().starts_with(command.invocation.trim())
                    }) {
                        composer.selected_command = None;
                    }
                    if value.trim().is_empty() {
                        composer.preview_suggestion_dismissed = false;
                    }
                    if should_auto_arm_choro_preview(&value, composer.preview_suggestion_dismissed)
                    {
                        composer.preview_armed = true;
                    }
                }
                cx.notify();
            }
        })
        .detach();
        let repositories = self.git_states.read(cx).repositories(project);
        let repository_path =
            (repositories.len() == 1).then(|| repositories[0].read(cx).repo_path.clone());
        self.new_agent_composer = Some(NewAgentComposer::new(
            project,
            repository_path,
            prompt,
            agent_defaults,
        ));
        if let (Some(defaults), Some(composer)) = (
            crate::ui::onboarding::agent_defaults(project, cx),
            self.new_agent_composer.as_mut(),
        ) {
            composer.provider = defaults.provider;
            composer.model = defaults.model;
            composer.effort = defaults.effort;
            composer.external_model_id = defaults.external_model_id;
            composer.external_model_label = defaults.external_model_label;
            composer.external_model_variants.clear();
        }
        self.focus_new_agent_composer(window, cx);
    }

    fn focus_new_agent_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(composer) = self.new_agent_composer.as_ref() {
            composer.prompt.update(cx, |input, cx| input.focus(window, cx));
        }
        self.composer_branch_query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.composer_model_query
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.composer_branch_expanded = false;
        self.refresh_open_code_models(false, cx);
        self.set_view_mode(CenterMode::Agents, cx);
        cx.notify();
    }

    pub fn open_new_agent_with_prompt(
        &mut self,
        project: ProjectId,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_new_agent_composer_for_project(project, window, cx);
        let Some(composer) = self.new_agent_composer.as_mut() else {
            return;
        };
        composer.prompt.update(cx, |input, cx| {
            input.set_value(prompt.clone(), window, cx);
            input.set_cursor_position(
                input_position_for_byte_offset(&prompt, prompt.len()),
                window,
                cx,
            );
            input.focus(window, cx);
        });
        composer.error = None;
        cx.notify();
    }

    pub(super) fn open_implementation_agent_for_doc(
        &mut self,
        project: ProjectId,
        relative_doc_path: PathBuf,
        doc_title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doc_path = relative_doc_path.to_string_lossy().to_string();
        let prompt = format!(
            "Implement the work described in @@{doc_path}.\n\nRead that doc first and use it as the source of truth. Make the needed code changes, update or add focused tests where they matter, and keep the implementation aligned with the doc. If the doc is ambiguous or conflicts with the codebase, stop and ask before making broad changes."
        );

        self.open_new_agent_composer_for_project(project, window, cx);

        let Some(composer) = self.new_agent_composer.as_mut() else {
            return;
        };
        if !composer.attachment_pastes_pending.is_empty() {
            composer.error = Some("Wait for the image to finish attaching.".into());
            cx.notify();
            return;
        }
        composer.reset_source_implementation();
        composer.prompt.update(cx, |input, cx| {
            input.set_value(prompt.clone(), window, cx);
            input.set_cursor_position(
                input_position_for_byte_offset(&prompt, prompt.len()),
                window,
                cx,
            );
            input.focus(window, cx);
        });
        composer.linked_docs.clear();
        composer.linked_docs.push(relative_doc_path.clone());
        composer.suggested_title = Some(implementation_agent_title(&doc_title, "doc"));
        composer.source_doc = Some(relative_doc_path.clone());
        if crate::ui::onboarding::defaults_doc_agent_to_plan(cx) {
            composer.interaction_mode = AgentInteractionMode::Plan;
        }
        composer.error = None;
        composer.doc_mention_selected = 0;
        composer.doc_mention_dismissed_query = None;
        composer.file_mention_selected = 0;
        composer.file_mention_dismissed_query = None;
        self.attach_studio_source_designs(project, Some(&relative_doc_path), None, cx);
        crate::ui::onboarding::emit_for_project(
            project,
            crate::ui::onboarding::OnboardingEvent::DocImplementOpened,
            cx,
        );
        cx.notify();
    }

    pub(super) fn start_new_agent_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self
            .new_agent_composer
            .as_ref()
            .map(|composer| composer.project)
        else {
            return;
        };
        let Some((project, workspace_root)) = self.project_by_id(project, cx) else {
            if let Some(composer) = self.new_agent_composer.as_mut() {
                composer.error = Some("Choose a project before starting.".into());
            }
            cx.notify();
            return;
        };
        let projects = self.workspace.read(cx).projects.clone();
        let Some(composer) = self.new_agent_composer.as_mut() else {
            return;
        };
        if let Some(error) = composer.studio_attachment_error.clone() {
            composer.error = Some(error);
            cx.notify();
            return;
        }
        if composer.starting {
            return;
        }
        if !composer.attachment_pastes_pending.is_empty() {
            composer.error = Some("Wait for the image to finish attaching, then send again.".into());
            cx.notify();
            return;
        }
        let composer_id = composer.id;
        let draft = composer.prompt.read(cx).value().trim().to_string();
        let selected_mentions = composer.selected_mentions.clone();
        let orbit_invocation = composer
            .selected_command
            .as_ref()
            .and_then(|command| command.orbit_module_id)
            .map(|module_id| (Uuid::new_v4(), module_id));
        let expert_snapshot = match composer
            .expert_snapshot
            .as_ref()
            .map(|e| experts::snapshot(e.profile.id))
            .transpose()
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                composer.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        if let Some(snapshot) = &expert_snapshot {
            if let Some(previous) = &composer.expert_snapshot {
                let model_override = composer.model != previous.profile.model
                    || composer.external_model_id.as_deref() != previous.profile.codex_model.as_ref().map(|model| model.id.as_str());
                let effort_override = composer.effort != previous.profile.effort;
                if !model_override {
                    composer.provider = snapshot.profile.provider;
                    composer.model = snapshot.profile.model;
                    composer.external_model_id = snapshot.profile.codex_model.as_ref().map(|model| model.id.clone());
                    composer.external_model_label = snapshot.profile.codex_model.as_ref().map(|model| model.name.clone());
                    composer.external_model_variants = snapshot.profile.codex_model.as_ref().map(|model| model.variants()).unwrap_or_default();
                }
                if !effort_override {
                    composer.effort = snapshot.profile.effort;
                }
            }
            if composer.provider != snapshot.profile.provider
                || !composer.model.efforts().contains(&composer.effort)
            {
                composer.error=Some("The Bandmate configuration changed. Select a compatible model and effort, or choose the bandmate again.".into());
                cx.notify();
                return;
            }
        }
        if !composer.provider.is_enabled() {
            composer.error = Some("Choose an available provider before starting.".into());
            cx.notify();
            return;
        }
        let submission_command = composer.selected_command.clone();
        let raw_doc = composer_mentions_submission_text(&draft, &selected_mentions, &projects);
        let raw_doc = agent_chat_submission_text(
            &raw_doc,
            submission_command.as_ref(),
            orbit_invocation.map(|(invocation_id, _)| invocation_id),
        );
        if raw_doc.is_empty() {
            composer.error = Some("Describe what the agent should do first.".into());
            cx.notify();
            return;
        }
        let preview_armed = composer.runtime == AgentRuntimeKind::Chat && composer.preview_armed;
        let raw_doc = preview_submission_text(&raw_doc, preview_armed);
        let raw_doc = memory_save_submission_text(&raw_doc);
        // Choro memory rides the first turn of every new agent — one budgeted
        // block, identical across Claude, Codex, and OpenCode.
        let (raw_doc, memory_ids) = memory_submission_text(&raw_doc, project);
        if !memory_ids.is_empty() {
            // Stamp usage off the UI thread; purely bookkeeping.
            cx.background_executor()
                .spawn(async move {
                    if let Ok(store) = ide_core::local_store::LocalStore::open_default() {
                        let _ = store.touch_memories_last_used(&memory_ids);
                    }
                })
                .detach();
        }
        let title = composer.suggested_title.clone().unwrap_or_else(|| {
            initial_agent_title(
                &draft,
                composer
                    .selected_command
                    .as_ref()
                    .map(|command| command.title.as_str()),
            )
        });
        let provider = composer.provider;
        let runtime = composer.runtime;
        let interaction_mode = composer.interaction_mode;
        let model = if composer.model.belongs_to(provider) {
            composer.model
        } else {
            AgentModel::default_for(provider)
        };
        let effort = composer.effort;
        let external_model_id = composer.external_model_id.clone();
        let external_model_label = composer.external_model_label.clone();
        let external_model_variants = composer.external_model_variants.clone();
        let access_mode = composer.access_mode;
        if provider == AgentKind::OpenCode && external_model_id.is_none() {
            composer.error = Some("Choose a model from your OpenCode installation first.".into());
            cx.notify();
            return;
        }
        let solo = composer.solo;
        let repository_path = composer.repository_path.clone();
        let lane_profile = composer.lane_profile;
        let solo_base = composer.solo_base.clone();
        let git_root = repository_path.as_deref().unwrap_or(&workspace_root);
        if solo && repository_path.is_none() {
            composer.error = Some("Choose a repository for Solo first.".into());
            cx.notify();
            return;
        }
        if solo && ide_core::git::read_head(git_root).is_err() {
            composer.error = Some("Solo needs a git repository with at least one commit.".into());
            cx.notify();
            return;
        }
        let message_display_text = composer_message_display_text(
            &draft,
            composer.selected_command.as_ref(),
            &selected_mentions,
        );
        let message_tags = composer_message_tags(
            composer.selected_command.as_ref(),
            &selected_mentions,
            preview_armed,
        );
        let linked_docs = composer.linked_docs.clone();
        let linked_tasks = composer.linked_tasks.clone();
        let attached_files = composer.attached_files.clone();
        let implementation_target = composer.implementation_target;
        let doc = prompt_with_attached_files(&raw_doc, &attached_files);
        let doc = if solo {
            format!(
                "{doc}\n\nChoro Docs available under `{DOCS_DIR_NAME}/` are read-only snapshots of the canonical project documents. Read them as source-of-truth context, but do not change their permissions or edit them in this Solo worktree. If a document itself should change, describe the proposed update explicitly so it can be reviewed against the canonical document."
            )
        } else {
            doc
        };
        let source_doc = composer
            .source_doc
            .clone()
            .filter(|source_doc| linked_docs.contains(source_doc));
        let source_task = composer
            .source_task
            .clone()
            .filter(|source_task| linked_tasks.iter().any(|task| task.same_issue(source_task)));
        let onboarding_source = if source_doc.is_some() {
            crate::ui::onboarding::AgentSource::Doc
        } else if source_task.is_some() {
            crate::ui::onboarding::AgentSource::Task
        } else {
            crate::ui::onboarding::AgentSource::FirstPrompt
        };
        self.workspace
            .update(cx, |workspace, cx| workspace.set_active(project, cx));
        if let Some(composer) = self
            .new_agent_composer
            .as_mut()
            .filter(|composer| composer.id == composer_id)
        {
            composer.starting = true;
            composer.error = None;
        }
        cx.notify();
        // The base is captured while `cwd` is still ours. The branch name is
        // assigned after agent creation so its id acts as a collision-free
        // reservation even before the asynchronous worktree exists.
        let solo_base_branch = if solo {
            solo_base.or_else(|| {
                ide_core::git::read_head(git_root)
                    .ok()
                    .and_then(|head| head.branch)
            })
        } else {
            None
        };
        let mut studio_handoffs = selected_mentions.iter().filter_map(ComposerMentionToken::studio_handoff_id).collect::<Vec<_>>();
        if let Some(ImplementationTarget::Studio(handoff)) = implementation_target { studio_handoffs.push(handoff); }
        studio_handoffs.sort();studio_handoffs.dedup();
        let studio_implementation = (!studio_handoffs.is_empty()).then(|| (workspace_root.clone(), studio_handoffs));
        let agent_id = self.agents.update(cx, |agents, cx| {
            let agent_id = agents.create_agent(
                project,
                workspace_root,
                repository_path.clone(),
                title.clone(),
                doc.clone(),
                provider,
                runtime,
                model,
                effort,
                access_mode,
                linked_docs,
                source_doc.clone(),
                linked_tasks,
                source_task,
                AgentStatus::InProgress,
                expert_snapshot.clone(),
                cx,
            );
            if provider == AgentKind::Codex {
                if let Some(id) = &external_model_id {
                    let selected = crate::state::codex::CodexModel {
                        id: id.clone(), name: external_model_label.clone().unwrap_or_else(|| id.clone()),
                        efforts: AgentEffort::supported_variants(&external_model_variants),
                        default_effort: Some(effort), is_default: false,
                    };
                    agents.update_codex_model(agent_id, Some(&selected), effort, cx);
                }
            } else if provider == AgentKind::Gemini {
                agents.update_gemini_model(agent_id, external_model_id.clone(), external_model_label.clone(), cx);
            } else if provider == AgentKind::OpenCode {
                if let (Some(id), Some(label)) =
                    (external_model_id.clone(), external_model_label.clone())
                {
                    agents.update_external_model(
                        agent_id,
                        id,
                        label,
                        external_model_variants.clone(),
                        cx,
                    );
                }
            }
            if solo {
                let branch = ide_core::lanes::solo_branch_name(&title, agent_id);
                agents.configure_solo(agent_id, branch, solo_base_branch, lane_profile, cx);
            }
            agent_id
        });
        // The provider can call Choro MCP tools on its first turn. Capture the
        // scoped record now, persist it away from GPUI, and only then start the
        // backend so MCP tools cannot race the normal debounced agent save.
        let (save_revision, agent_store) = self
            .agents
            .update(cx, |agents, _| agents.durable_snapshot());
        let (workspace_revision, workspace_config) = self
            .workspace
            .update(cx, |workspace, _| workspace.durable_snapshot());
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let persisted = cx
                .background_executor()
                .spawn(async move {
                    crate::state::workspace::persist_workspace_snapshot(
                        workspace_revision,
                        workspace_config,
                    )?;
                    crate::state::agents::persist_agent_store_snapshot(save_revision, agent_store)?;
                    if let Some((root, handoffs)) = studio_implementation {
                        let store = ide_core::studio::StudioStore::for_project(root)?;
                        for handoff in handoffs { store.link_implementation_agent(handoff, agent_id)?; }
                    }

                    if runtime == AgentRuntimeKind::Chat
                        && matches!(provider, AgentKind::Codex | AgentKind::Claude)
                    {
                        experts::authorize(
                            agent_id,
                            &draft,
                            &[],
                            interaction_mode == AgentInteractionMode::Plan,
                        )?;
                    }
                    Ok::<(), anyhow::Error>(())
                })
                .await;
            if let Err(error) = persisted {
                this.update(cx, |this, cx| {
                    let message = format!("Could not save agent before starting: {error:#}");
                    eprintln!("{message}");
                    this.rollback_new_agent_launch(agent_id, project, composer_id, message, cx);
                })
                .ok();
                return;
            }

            if let Some((invocation_id, module_id)) = orbit_invocation {
                let created = cx
                    .background_executor()
                    .spawn(async move {
                        create_orbit_invocation(invocation_id, agent_id, project, module_id)
                    })
                    .await;
                if let Err(error) = created {
                    this.update(cx, |this, cx| {
                        let message = format!("Could not start Orbit access: {error:#}");
                        eprintln!("{message}");
                        this.rollback_new_agent_launch(agent_id, project, composer_id, message, cx);
                    })
                    .ok();
                    return;
                }
                this.update(cx, |this, _| {
                    this.orbit_active_invocations
                        .insert(agent_id, invocation_id);
                })
                .ok();
            }

            this.update(cx, |this, cx| {
                this.refresh_studio_catalog(project, cx);
                this.agent_chats.update(cx, |chats, cx| {
                    let session = chats.ensure_session(agent_id, title.clone(), cx);
                    session.interaction_mode = interaction_mode;
                    chats.append_message(
                        agent_id,
                        AgentChatMessage::User {
                            text: doc,
                            display_text: Some(message_display_text),
                            tags: message_tags,
                            created_at: unix_now_secs(),
                        },
                        cx,
                    );
                });
                clear_new_agent_draft(
                    &mut this.new_agent_composer,
                    &mut this.new_agent_drafts,
                    project,
                    composer_id,
                );
                cx.notify();
            })
            .ok();

            // A Solo's start is deferred behind lane setup and needs no
            // window; every other runtime starts after the durable write.
            if solo {
                this.update(cx, |this, cx| {
                    let started =
                        this.ensure_solo_lane_then_start(agent_id, CenterMode::Agents, cx);
                    if started {
                        crate::ui::onboarding::emit_for_project(
                            project,
                            crate::ui::onboarding::OnboardingEvent::AgentStarted {
                                id: agent_id,
                                source: onboarding_source,
                            },
                            cx,
                        );
                        if let Some(source_doc) = source_doc {
                            if let Err(error) = this.docs.update(cx, |docs, cx| {
                                docs.set_doc_implementor(project, &source_doc, Some(agent_id), cx)
                            }) {
                                eprintln!("failed to set doc implementor: {error:#}");
                            }
                        }
                    }
                })
                .ok();
            } else {
                window_handle
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            let started =
                                this.start_agent_in_mode(agent_id, CenterMode::Agents, window, cx);
                            if started {
                                crate::ui::onboarding::emit_for_project(
                                    project,
                                    crate::ui::onboarding::OnboardingEvent::AgentStarted {
                                        id: agent_id,
                                        source: onboarding_source,
                                    },
                                    cx,
                                );
                                if let Some(source_doc) = source_doc {
                                    if let Err(error) = this.docs.update(cx, |docs, cx| {
                                        docs.set_doc_implementor(
                                            project,
                                            &source_doc,
                                            Some(agent_id),
                                            cx,
                                        )
                                    }) {
                                        eprintln!("failed to set doc implementor: {error:#}");
                                    }
                                }
                            }
                        })
                        .ok();
                    })
                    .ok();
            }
        })
        .detach();
    }

    fn rollback_new_agent_launch(
        &mut self,
        agent_id: Uuid,
        project: ProjectId,
        composer_id: Uuid,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.agents.update(cx, |agents, cx| {
            agents.discard_before_start(agent_id, cx);
        });
        if let Some(composer) = find_new_agent_draft(
            &mut self.new_agent_composer,
            &mut self.new_agent_drafts,
            project,
            composer_id,
        )
        {
            composer.starting = false;
            composer.error = Some(message);
        }
        cx.notify();
    }

    pub(super) fn paste_image_into_new_agent_composer(
        &mut self,
        report_missing: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let _slow_operation =
            crate::ui::performance::UiOperationTimer::start("new_agent.clipboard_read");
        let Some((project, composer_id)) = self
            .new_agent_composer
            .as_ref()
            .map(|composer| (composer.project, composer.id))
        else {
            return false;
        };
        let Some(image) = cx.read_from_clipboard().and_then(clipboard_image_from_item) else {
            if report_missing {
                if let Some(composer) = self.new_agent_composer.as_mut() {
                    composer.error = Some("Copy an image first, then paste it here.".into());
                }
                cx.notify();
            }
            return false;
        };
        if self.project_by_id(project, cx).is_none() {
            if let Some(composer) = self.new_agent_composer.as_mut() {
                composer.error = Some("Choose a project before attaching images.".into());
            }
            cx.notify();
            return false;
        }

        let Some(composer) = self.new_agent_composer.as_mut() else {
            return false;
        };
        let paste_id = composer.attachment_pastes_pending.start();
        composer.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { materialize_project_clipboard_image(project, &image) })
                .await;
            this.update(cx, |this, cx| {
                let Some(composer) = find_new_agent_draft(
                    &mut this.new_agent_composer,
                    &mut this.new_agent_drafts,
                    project,
                    composer_id,
                )
                else {
                    return;
                };
                if !composer.attachment_pastes_pending.finish(paste_id) {
                    return;
                }
                match result {
                    Ok(path) => {
                        composer.attached_files.push(path);
                        composer.error = None;
                    }
                    Err(error) => {
                        composer.error = Some(format!("Could not attach image: {error:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        true
    }

    pub(super) fn attach_paths_to_new_agent_composer(
        &mut self,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> bool {
        let dropped_files = paths
            .iter()
            .filter(|path| path.is_file())
            .cloned()
            .collect::<Vec<_>>();
        if dropped_files.is_empty() {
            return false;
        }

        if let Some(composer) = self.new_agent_composer.as_mut() {
            for path in dropped_files {
                if !composer
                    .attached_files
                    .iter()
                    .any(|existing| existing == &path)
                {
                    composer.attached_files.push(path);
                }
            }
            composer.error = None;
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn insert_doc_mention_into_composer(
        &mut self,
        relative_path: PathBuf,
        mention: ComposerDocMention,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self
            .new_agent_composer
            .as_ref()
            .map(|composer| composer.prompt.clone())
        else {
            return;
        };
        let current = prompt.read(cx).value().to_string();
        if mention.range.start > mention.range.end || mention.range.end > current.len() {
            return;
        }
        let (next, cursor) = apply_composer_doc_mention(&current, &mention, &relative_path);
        prompt.update(cx, |input, cx| {
            input.set_value(next.clone(), window, cx);
            input.set_cursor_position(input_position_for_byte_offset(&next, cursor), window, cx);
            input.focus(window, cx);
        });
        if let Some(composer) = self.new_agent_composer.as_mut() {
            let title = relative_path
                .file_stem()
                .and_then(|name| name.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| relative_path.to_string_lossy().to_string());
            let token = ComposerMentionToken::doc(title, &relative_path);
            if !composer.selected_mentions.contains(&token) {
                composer.selected_mentions.push(token);
            }
            if !composer.linked_docs.contains(&relative_path) {
                composer.linked_docs.push(relative_path);
            }
            composer.doc_mention_selected = 0;
            composer.doc_mention_dismissed_query = None;
            composer.error = None;
        }
        cx.notify();
    }

    pub(super) fn insert_project_mention_into_composer(
        &mut self,
        project: ComposerProjectEntry,
        mention: ComposerProjectMention,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self
            .new_agent_composer
            .as_ref()
            .map(|composer| composer.prompt.clone())
        else {
            return;
        };
        let current = prompt.read(cx).value().to_string();
        if mention.range.start > mention.range.end || mention.range.end > current.len() {
            return;
        }
        let (next, cursor) = remove_composer_project_mention(&current, &mention);
        prompt.update(cx, |input, cx| {
            input.set_value(next.clone(), window, cx);
            input.set_cursor_position(input_position_for_byte_offset(&next, cursor), window, cx);
            input.focus(window, cx);
        });
        if let Some(composer) = self.new_agent_composer.as_mut() {
            let token = ComposerMentionToken::project_entry(&project);
            if !composer.selected_mentions.iter().any(|selected| {
                selected.kind == ComposerMentionKind::Project
                    && selected.project_id == token.project_id
            }) {
                composer.selected_mentions.push(token);
            }
            composer.project_mention_selected = 0;
            composer.project_mention_dismissed_query = None;
            composer.error = None;
        }
        cx.notify();
    }

    pub(super) fn insert_slash_command_into_composer(
        &mut self,
        command: AgentCapability,
        query: AgentChatSlashQuery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self
            .new_agent_composer
            .as_ref()
            .map(|composer| composer.prompt.clone())
        else {
            return;
        };
        if command.source == AgentCapabilitySource::Delegate {
            if !self.workspace.read(cx).beta_features.delegation {
                if let Some(composer) = self.new_agent_composer.as_mut() {
                    composer.error = Some(ide_core::delegation::BETA_DISABLED.into());
                }
                cx.notify();
                return;
            }
            let current = prompt.read(cx).value().to_string();
            let (next, _) = remove_agent_chat_slash_query(&current, &query);
            prompt.update(cx, |input, cx| {
                input.set_value(format!("Delegate: {}", next.trim_start()), window, cx);
                input.focus(window, cx);
            });
            cx.notify();
            return;
        }
        if let Some(id) = command.expert_id {
            let current = prompt.read(cx).value().to_string();
            let (next, _) = remove_agent_chat_slash_query(&current, &query);
            prompt.update(cx, |input, cx| input.set_value(next, window, cx));
            self.select_expert(id, cx);
            return;
        }
        let current = prompt.read(cx).value().to_string();
        if query.range.start > query.range.end || query.range.end > current.len() {
            return;
        }
        let (next, cursor) = remove_agent_chat_slash_query(&current, &query);
        let (next, cursor) = insert_agent_chat_command_invocation(&next, cursor, &command);
        prompt.update(cx, |input, cx| {
            input.set_value(next.clone(), window, cx);
            input.set_cursor_position(input_position_for_byte_offset(&next, cursor), window, cx);
            input.focus(window, cx);
        });
        if let Some(composer) = self.new_agent_composer.as_mut() {
            if command.is_choro_preview() {
                composer.preview_armed = true;
                composer.preview_suggestion_dismissed = false;
            } else {
                composer.selected_command = Some(command);
            }
            composer.slash_selection = 0;
            composer.slash_dismissed_query = None;
            composer.error = None;
        }
        cx.notify();
    }

    pub(super) fn insert_design_mention_into_composer(
        &mut self,
        reference: ProjectReference,
        mention: ComposerDocMention,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self
            .new_agent_composer
            .as_ref()
            .map(|composer| composer.prompt.clone())
        else {
            return;
        };
        let current = prompt.read(cx).value().to_string();
        if mention.range.start > mention.range.end || mention.range.end > current.len() {
            return;
        }
        let studio_token = match self.studio_reference_token(&reference, cx) {
            Ok(studio) => studio,
            Err(error) => { if let Some(composer) = self.new_agent_composer.as_mut() { composer.error = Some(format!("Could not attach Studio design: {error:#}")); } cx.notify();return; }
        };
        let preview = crate::state::designs::reference_absolute_preview_path(&reference)
            .filter(|path| path.is_file());
        let replacement = if let Some(token) = studio_token.as_ref() {
            token.invocation()
        } else if preview.is_some() {
            String::new()
        } else {
            format!("{} ", reference.source)
        };
        let next = format!(
            "{}{}{}",
            &current[..mention.range.start],
            replacement,
            &current[mention.range.end..]
        );
        let cursor = mention.range.start + replacement.len();
        prompt.update(cx, |input, cx| {
            input.set_value(next.clone(), window, cx);
            input.set_cursor_position(input_position_for_byte_offset(&next, cursor), window, cx);
            input.focus(window, cx);
        });
        if let Some(composer) = self.new_agent_composer.as_mut() {
            if let Some(token) = studio_token {
                if !composer.selected_mentions.contains(&token) {
                    composer.selected_mentions.push(token);
                }
            }
            if let Some(path) = preview {
                if !composer.attached_files.contains(&path) {
                    composer.attached_files.push(path);
                }
            }
            composer.doc_mention_selected = 0;
            composer.doc_mention_dismissed_query = None;
            composer.error = None;
        }
        cx.notify();
    }

    pub(super) fn insert_file_mention_into_composer(
        &mut self,
        file: ComposerFileEntry,
        mention: ComposerFileMention,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self
            .new_agent_composer
            .as_ref()
            .map(|composer| composer.prompt.clone())
        else {
            return;
        };
        let current = prompt.read(cx).value().to_string();
        if mention.range.start > mention.range.end || mention.range.end > current.len() {
            return;
        }
        let (next, cursor) = apply_composer_file_mention(&current, &mention, &file.relative_label);
        prompt.update(cx, |input, cx| {
            input.set_value(next.clone(), window, cx);
            input.set_cursor_position(input_position_for_byte_offset(&next, cursor), window, cx);
            input.focus(window, cx);
        });
        if let Some(composer) = self.new_agent_composer.as_mut() {
            let token = ComposerMentionToken::file(&file);
            if !composer.selected_mentions.contains(&token) {
                composer.selected_mentions.push(token);
            }
            composer.file_mention_selected = 0;
            composer.file_mention_dismissed_query = None;
            composer.error = None;
        }
        cx.notify();
    }
}

#[cfg(all(test, feature = "ui-layout-tests"))]
#[path = "new_agent_draft_tests.rs"]
mod tests;
