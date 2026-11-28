//! Read the same account's ACP session options without signing in or prompting.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GeminiModel {
    pub id: String,
    pub name: String,
    pub reported: bool,
}

impl GeminiModel {
    pub fn menu_label(&self) -> String {
        if self.reported {
            self.name.clone()
        } else {
            format!("{} · Access unverified", self.name)
        }
    }
}

/// Published Google coding models, verified November 21, 2026 against:
/// https://antigravity.google/docs/cli/headless/#select-a-model-effort-or-agent
/// These entries describe released models, not account entitlements. Live
/// discovery confirms exact IDs and can introduce models beyond this list.
const GOOGLE_MODELS: &[(&str, &str)] = &[
    ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
    ("gemini-4-neon-medium", "Gemini 4 Neon (Medium)"),
    ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
    ("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"),
    ("gemini-4-carbon-high", "Gemini 4 Carbon (High)"),
    ("gemini-4-carbon-medium", "Gemini 4 Carbon (Medium)"),
    ("gemini-4-carbon-low", "Gemini 4 Carbon (Low)"),
    ("gemini-4-argon-high", "Gemini 4 Argon (High)"),
    ("gemini-4-argon-medium", "Gemini 4 Argon (Medium)"),
    ("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)"),
    ("gemini-4-hydrogen-medium", "Gemini 4 Hydrogen (Medium)"),
    ("gemini-4-hydrogen-low", "Gemini 4 Hydrogen (Low)"),
    ("gemini-4-hydrogen-xhigh", "Gemini 4 Hydrogen (XHigh)"),
    ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
    ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
    ("gemini-pro-orchestrator-argon", "Orchestrator (Argon)"),
    ("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)"),
    ("gemini-3.8-flash-medium", "Gemini 3.8 Flash (Medium)"),
    ("gemini-3.8-flash-low", "Gemini 3.8 Flash (Low)"),
    ("gemini-3.7-flash-high", "Gemini 3.7 Flash (High)"),
    ("gemini-3.7-flash-medium", "Gemini 3.7 Flash (Medium)"),
    ("gemini-3.6-flash-high", "Gemini 3.6 Flash (High)"),
    ("gemini-3.6-flash-medium", "Gemini 3.6 Flash (Medium)"),
    ("gemini-3.1-pro-high", "Gemini 3.1 Pro (High)"),
];

pub(crate) fn model_choices(live: &[GeminiModel]) -> Vec<GeminiModel> {
    let mut choices = GOOGLE_MODELS.iter().map(|&(id, name)| {
        live.iter().find(|model| model.id == id).cloned().unwrap_or_else(|| GeminiModel {
            id: id.into(), name: name.into(), reported: false,
        })
    }).collect::<Vec<_>>();
    for model in live {
        if !choices.iter().any(|choice| choice.id == model.id) {
            choices.push(model.clone());
        }
    }
    choices
}

fn collect_options(options: &[Value], models: &mut Vec<GeminiModel>) {
    for option in options {
        if let Some(group) = option.get("options").and_then(Value::as_array) {
            collect_options(group, models);
            continue;
        }
        let Some(id) = option.get("value").or_else(|| option.get("modelId")).and_then(Value::as_str).filter(|id| !id.trim().is_empty()) else { continue; };
        if models.iter().any(|model| model.id == id) { continue; }
        let name = option.get("name").and_then(Value::as_str).filter(|name| !name.trim().is_empty()).unwrap_or(id);
        models.push(GeminiModel { id: id.into(), name: name.into(), reported: true });
    }
}

pub(super) fn model_config(session: &Value) -> Option<&Value> {
    session.get("configOptions")?.as_array()?.iter().find(|option| {
        option.get("category").and_then(Value::as_str) == Some("model")
            || option.get("id").and_then(Value::as_str) == Some("model")
    })
}

pub(super) fn parse_models(session: &Value) -> anyhow::Result<Vec<GeminiModel>> {
    let mut models = Vec::new();
    // This list includes Google's model + thinking-level combinations. Keep
    // their exact IDs so each choice works in chat, generation and the CLI.
    if let Some(options) = session.pointer("/models/availableModels").and_then(Value::as_array).filter(|options| !options.is_empty()) {
        collect_options(options, &mut models);
    }
    // Some servers publish new models only in configOptions while retaining a
    // nonempty legacy list. Merge both, avoiding a duplicate base-model row
    // when the legacy list already supplies its thinking-level combinations.
    let mut modern = Vec::new();
    if let Some(options) = model_config(session).and_then(|option| option.get("options")).and_then(Value::as_array) {
        collect_options(options, &mut modern);
    }
    for model in modern {
        let covered = models.iter().any(|legacy| legacy.id == model.id
            || legacy.id.strip_prefix(model.id.as_str()).is_some_and(|suffix| {
                matches!(suffix, "-low" | "-medium" | "-high" | "-xhigh" | "-max")
            }));
        if !covered { models.push(model); }
    }
    anyhow::ensure!(!models.is_empty(), "Google did not report model choices. Start a Gemini chat to sign in, then refresh models.");
    Ok(models)
}

pub(crate) fn discover(root: &Path) -> anyhow::Result<Option<Vec<GeminiModel>>> {
    // Opening a picker must never install software or open a sign-in browser.
    if google_runtime::cached_executable().is_none() { return Ok(None); }
    let agent = AgentRecord::new(
        ide_core::ProjectId(uuid::Uuid::new_v4()), root.into(), "Model discovery", "",
        AgentKind::Gemini, AgentModel::GeminiDefault, AgentEffort::Medium,
        AgentAccessMode::AskForApproval,
    );
    let (_commands, rx) = crossbeam_channel::unbounded();
    let (events, _output) = event_channel();
    let mut runtime = start_runtime(agent, AgentInteractionMode::Default, rx, events, Arc::new(AtomicBool::new(false)))?;
    // Google's standalone server can need a cold extraction on Windows.
    runtime.deadline = Some(Instant::now() + Duration::from_secs(30));
    runtime.deny_all_tools = true;
    let session = runtime.initialize_session(false, json!([]))?;
    Ok(Some(parse_models(&session)?))
}

pub(super) fn config_accepts_model(session: &Value, id: &str) -> bool {
    let mut models = Vec::new();
    if let Some(options) = model_config(session).and_then(|option| option.get("options")).and_then(Value::as_array) {
        collect_options(options, &mut models);
    }
    models.iter().any(|model| model.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_grouped_live_options_without_assuming_google_model_ids() {
        let session = json!({"configOptions":[{"id":"reasoning","options":[{"value":"high"}]},
            {"id":"model","category":"model","options":[
                {"name":"Google","options":[{"value":"future-gemini","name":"Future Gemini"}]},
                {"value":"other-provider","name":"Other model"},
                {"value":"future-gemini"}, {"value":""}
            ]}]});
        let models = parse_models(&session).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0], GeminiModel { id: "future-gemini".into(), name: "Future Gemini".into(), reported: true });
        assert_eq!(models[1].id, "other-provider");
    }

    #[test]
    fn reads_legacy_acp_models_and_rejects_missing_catalogs() {
        let models = parse_models(&json!({"models":{"availableModels":[{"modelId":"future","name":"Future"}]}})).unwrap();
        assert_eq!(models[0].id, "future");
        assert!(parse_models(&json!({})).is_err());
        assert!(parse_models(&json!({"configOptions":[{"id":"model","options":[]}]})).is_err());
    }

    #[test]
    fn keeps_thinking_combinations_and_routes_modern_and_legacy_ids_correctly() {
        let session = json!({
            "models":{"availableModels":[{"modelId":"gemini-future-low","name":"Future (Low)"},{"modelId":"gemini-future-high","name":"Future (High)"}]},
            "configOptions":[{"id":"model","options":[{"value":"gemini-future","name":"Future"}]}]
        });
        assert_eq!(parse_models(&session).unwrap().len(), 2);
        assert!(config_accepts_model(&session, "gemini-future"));
        assert!(!config_accepts_model(&session, "gemini-future-low"));
    }

    #[test]
    fn modern_only_models_are_not_hidden_by_a_nonempty_legacy_list() {
        let models = parse_models(&json!({
            "models":{"availableModels":[{"modelId":"gemini-3.8-flash-high","name":"Flash (High)"}]},
            "configOptions":[{"category":"model","id":"model","options":[
                {"value":"gemini-3.8-flash","name":"Flash"},
                {"value":"gemini-4-neon","name":"Neon"}
            ]}]
        })).unwrap();
        assert_eq!(models.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(),
            ["gemini-3.8-flash-high", "gemini-4-neon"]);
        assert!(models.iter().all(|model| model.reported));
    }

    #[test]
    fn published_models_survive_restricted_catalogs_and_live_entries_win() {
        let live = parse_models(&json!({"models":{"availableModels":[
            {"modelId":"gemini-3.8-flash-high","name":"Live Flash"},
            {"modelId":"future-google","name":"Future Google"}
        ]}})).unwrap();
        let choices = model_choices(&live);
        let ids = choices.iter().map(|model| model.id.as_str()).collect::<HashSet<_>>();
        assert_eq!(ids.len(), choices.len());
        for id in ["gemini-4-neon-xhigh", "gemini-4-carbon-high", "gemini-4-argon-medium",
            "gemini-4-hydrogen-low", "gemini-pro-orchestrator-neon", "gemini-pro-orchestrator",
            "gemini-pro-orchestrator-argon", "gemini-3.7-flash-medium", "gemini-3.6-flash-medium", "gemini-3.1-pro-high"] {
            assert!(ids.contains(id), "Missing published Google model: {id}");
        }
        let neon = choices.iter().find(|model| model.id == "gemini-4-neon-xhigh").unwrap();
        assert!(!neon.reported);
        assert!(neon.menu_label().contains("Access unverified"));
        let flash = choices.iter().find(|model| model.id == "gemini-3.8-flash-high").unwrap();
        assert_eq!(flash.menu_label(), "Live Flash");
        assert!(flash.reported);
        assert!(ids.contains("future-google"));
        assert!(model_choices(&[]).iter().any(|model| model.id == neon.id));
    }

    #[test]
    #[ignore = "requires an installed Google ACP server and existing Choro Google sign-in"]
    fn live_google_models_and_quick_ask_use_the_same_connection() {
        assert!(std::env::var_os("GEMINI_ACP_CLI").is_some(), "Set GEMINI_ACP_CLI explicitly for the live check");
        let root = Path::new("/tmp");
        let models = discover(root).unwrap().expect("Google ACP is installed");
        assert!(!models.is_empty());
        for model in &models { eprintln!("Google model: {} ({})", model.name, model.id); }
        let answer = one_shot_generation(root, Some(&models[0].id), "Reply exactly OK. Do not use tools.".into(), &[], Duration::from_secs(60), true).unwrap();
        assert_eq!(answer.trim(), "OK");
    }
}
