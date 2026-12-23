//! `inspect_image`: look at one image file and answer a question about it.
//!
//! ZeroLite (prompt-cache-prefix R9). An image a tool produced reaches the
//! conversation as a path in the result text, never as pixels, so that no
//! request has to rewrite a message the provider already cached. This tool
//! is how the model looks at such an image: it sends the image and the
//! question in a request of their own, with no tools and no conversation,
//! and returns the answer as text.

use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;
use zeroclaw_api::model_provider::{ChatMessage, ChatRequest, ModelProvider};
use zeroclaw_api::tool::{Tool, ToolOutput, ToolResult};
use zeroclaw_config::policy::SecurityPolicy;
use zeroclaw_providers::ProviderDispatch;

const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// The last choice offered when the user picks the viewing model.
const TYPE_ANOTHER: &str = "Type another one";

const VIEWER_INSTRUCTIONS: &str = "You are looking at one image on behalf of an assistant that \
cannot see it. Answer the question from what is visible in the image. Be specific about \
positions, shapes, colours and text. If the image does not show what the question asks about, \
say so instead of guessing.";

pub struct InspectImageTool {
    // Pre-canonicalization path-allowlist enforcement lives in the
    // PathGuardedTool wrapper; this tool applies the read-side boundary to
    // the resolved path, as `image_info` does.
    security: Arc<SecurityPolicy>,
    config: Arc<zeroclaw_config::schema::Config>,
    /// The calling agent's own provider entry, `(family, alias)`.
    agent_family: String,
    agent_alias: String,
}

/// One configured provider entry and the model it is asked for.
struct Route {
    family: String,
    alias: String,
    model: String,
    temperature: Option<f64>,
    api_key: Option<String>,
}

impl Route {
    fn reference(&self) -> String {
        format!("{}.{}", self.family, self.alias)
    }
}

impl InspectImageTool {
    pub fn new(
        security: Arc<SecurityPolicy>,
        config: Arc<zeroclaw_config::schema::Config>,
        agent_family: String,
        agent_alias: String,
    ) -> Self {
        Self {
            security,
            config,
            agent_family,
            agent_alias,
        }
    }

    /// The configured entry `family.alias`, asked for `model` or its own.
    fn route(&self, family: &str, alias: &str, model: Option<&str>) -> Option<Route> {
        let (family, alias, entry) = self
            .config
            .providers
            .models
            .iter_entries()
            .find(|(ty, al, _)| *ty == family && *al == alias)?;
        Some(Route {
            family: family.to_string(),
            alias: alias.to_string(),
            model: model.map(str::to_string).or_else(|| entry.model.clone())?,
            temperature: entry.temperature,
            api_key: entry.api_key.clone(),
        })
    }

    /// Built on a blocking worker: the factory may drive a blocking HTTP
    /// client (see `LlmTaskTool::build_model_provider`).
    async fn build_model_provider(&self, route: &Route) -> Result<Box<dyn ModelProvider>, String> {
        let config = Arc::clone(&self.config);
        let family = route.family.clone();
        let alias = route.alias.clone();
        let api_key = route.api_key.clone();
        let options =
            zeroclaw_providers::provider_runtime_options_for_alias(&config, &family, &alias);
        tokio::task::spawn_blocking(move || {
            zeroclaw_providers::create_model_provider_for_alias(
                &config,
                &family,
                &alias,
                api_key.as_deref(),
                &options,
            )
        })
        .await
        .map_err(|error| format!("Provider construction failed: {error}"))?
        .map_err(|error| format!("Failed to create model_provider: {error}"))
    }

    /// The model that looks at the image, in this order: the one the caller
    /// named; the agent's own model when it accepts images; the configured
    /// `[multimodal] vision_model_provider`. With none of these the caller
    /// is told how to ask the user, with the choices to offer.
    async fn viewer(
        &self,
        requested: Option<&str>,
    ) -> Result<(Box<dyn ModelProvider>, Route), String> {
        if let Some(reference) = requested {
            let route = reference
                .split_once('.')
                .and_then(|(family, alias)| self.route(family, alias, None))
                .or_else(|| self.route_for_model(reference));
            let Some(route) = route else {
                return Err(format!(
                    "No configured model provider or model '{reference}'. {}",
                    self.how_to_ask().await
                ));
            };
            let provider = self.build_model_provider(&route).await?;
            if !provider.capabilities_for_model(&route.model).vision {
                return Err(format!(
                    "'{reference}' ({}) cannot look at images. {}",
                    route.model,
                    self.how_to_ask().await
                ));
            }
            return Ok((provider, route));
        }

        // A failure to build the agent's own provider does not end the search:
        // the configured vision route may still work. The error is kept for
        // the final message if it does not.
        let mut agent_error = None;
        if let Some(route) = self.route(&self.agent_family, &self.agent_alias, None) {
            match self.build_model_provider(&route).await {
                Ok(provider) if provider.capabilities_for_model(&route.model).vision => {
                    return Ok((provider, route));
                }
                Ok(_) => {}
                Err(error) => agent_error = Some(format!("{}: {error}", route.reference())),
            }
        }

        // Why the configured vision route cannot serve, so the user looks at
        // that setting instead of being told there is none.
        let multimodal = &self.config.multimodal;
        let route_problem = match multimodal.vision_model_provider.as_deref() {
            None => "no vision model is configured.".to_string(),
            Some(reference) => {
                let route = reference.split_once('.').and_then(|(family, alias)| {
                    self.route(family, alias, multimodal.vision_model.as_deref())
                });
                match route {
                    None => format!(
                        "the configured [multimodal] vision_model_provider '{reference}' is not a \
                         configured provider (family.alias) with a model."
                    ),
                    Some(route) => match self.build_model_provider(&route).await {
                        Ok(provider) if provider.capabilities_for_model(&route.model).vision => {
                            return Ok((provider, route));
                        }
                        Ok(_) => format!(
                            "the configured [multimodal] vision_model_provider '{reference}' ({}) \
                             cannot look at images either.",
                            route.model
                        ),
                        Err(error) => format!(
                            "the configured [multimodal] vision_model_provider '{reference}' could \
                             not be built ({error})."
                        ),
                    },
                }
            }
        };

        let agent_note = agent_error
            .map(|error| format!(" The current model's provider could not be built ({error})."))
            .unwrap_or_default();
        Err(format!(
            "The current model cannot look at images and {route_problem}{agent_note} {}",
            self.how_to_ask().await
        ))
    }

    /// The first configured entry whose model is `model`: a user who types an
    /// answer may give the model's name instead of `family.alias`.
    fn route_for_model(&self, model: &str) -> Option<Route> {
        let (family, alias, _) = self
            .config
            .providers
            .models
            .iter_entries()
            .find(|(_, _, entry)| entry.model.as_deref() == Some(model))?;
        self.route(family, alias, None)
    }

    /// The configured entries that declare vision, as `family.alias (model)`.
    /// An entry whose provider cannot be built is left out.
    async fn entries_with_vision(&self) -> Vec<String> {
        let routes: Vec<Route> = self
            .config
            .providers
            .models
            .iter_entries()
            .filter_map(|(family, alias, _)| self.route(family, alias, None))
            .collect();
        let mut entries = Vec::new();
        for route in routes {
            if let Ok(provider) = self.build_model_provider(&route).await
                && provider.capabilities_for_model(&route.model).vision
            {
                entries.push(format!("{} ({})", route.reference(), route.model));
            }
        }
        entries
    }

    /// What the caller does next when it has no model to look with: one
    /// `ask_user` question with a choice per model that can, and a last one
    /// for an answer the user types.
    async fn how_to_ask(&self) -> String {
        let mut choices = self.entries_with_vision().await;
        choices.push(TYPE_ANOTHER.to_string());
        format!(
            "Ask the user which model should look at the image: call ask_user with `choices` set \
             to exactly {}. If they pick \"{TYPE_ANOTHER}\", call ask_user again without \
             `choices` and ask for a configured provider (family.alias) or its model name. If you \
             have no ask_user tool, ask in your reply and list the same choices. Then call \
             inspect_image again with `model_provider` set to the answer, without the part in \
             parentheses.",
            json!(choices)
        )
    }

    /// The image at `path` and `question`, sent to `provider` alone.
    async fn ask(
        &self,
        provider: &dyn ModelProvider,
        route: &Route,
        path: &str,
        question: &str,
    ) -> Result<String, String> {
        let messages = vec![
            ChatMessage::system(VIEWER_INSTRUCTIONS),
            ChatMessage::user(format!("{question}\n\n[IMAGE:{path}]")),
        ];
        let prepared = zeroclaw_providers::multimodal::prepare_messages_for_provider(
            &messages,
            &self.config.multimodal,
        )
        .await
        .map_err(|error| format!("Failed to load the image: {error}"))?;
        if !prepared.contains_images {
            return Err(format!("The image at {path} could not be loaded."));
        }
        let response = ProviderDispatch::from_ref(provider)
            .chat(
                ChatRequest {
                    messages: &prepared.messages,
                    tools: None,
                    thinking: None,
                },
                &route.model,
                route.temperature,
            )
            .await
            .map_err(|error| {
                format!("The image request to {} failed: {error}", route.reference())
            })?;
        match response.text {
            Some(text) if !text.trim().is_empty() => Ok(text),
            _ => Err("The model returned no answer about the image.".to_string()),
        }
    }
}

fn failure(error: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: ToolOutput::default(),
        error: Some(error.into()),
    }
}

#[async_trait]
impl Tool for InspectImageTool {
    fn name(&self) -> &str {
        "inspect_image"
    }

    fn description(&self) -> &str {
        "Ask one question about an image file. A separate request looks at the picture and only \
         its written answer comes back, so the picture takes no room in this conversation. Good \
         for a single check; you do not see the picture yourself. Call this with the file's path \
         and say what you need to know."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the image file (absolute or relative to workspace)"
                },
                "question": {
                    "type": "string",
                    "description": "What you need to know about the image. Be specific: what to \
                                    check, compare or read."
                },
                "model_provider": {
                    "type": "string",
                    "description": "Optional. A configured model provider, as family.alias, or \
                                    its model name, to look at the image. Leave it out unless this tool told you to \
                                    ask the user for one."
                }
            },
            "required": ["path", "question"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let Some(path_str) = args.get("path").and_then(|v| v.as_str()) else {
            return Ok(failure("Missing 'path' parameter"));
        };
        let question = match args.get("question").and_then(|v| v.as_str()) {
            Some(question) if !question.trim().is_empty() => question,
            _ => return Ok(failure("Missing or empty 'question' parameter")),
        };

        let full_path = self.security.resolve_tool_path(path_str);
        let resolved_path = match tokio::fs::canonicalize(&full_path).await {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(failure(format!("File not found: {path_str}")));
            }
            Err(error) => return Ok(failure(format!("Failed to resolve file path: {error}"))),
        };
        if !self.security.is_resolved_path_readable(&resolved_path) {
            return Ok(failure(
                "Resolved image path is outside the allowed readable roots.",
            ));
        }
        match tokio::fs::metadata(&resolved_path).await {
            Ok(metadata) if metadata.len() > MAX_IMAGE_BYTES => {
                return Ok(failure(format!(
                    "Image too large: {} bytes (max {MAX_IMAGE_BYTES} bytes)",
                    metadata.len()
                )));
            }
            Ok(_) => {}
            Err(error) => return Ok(failure(format!("Failed to read file metadata: {error}"))),
        }

        let requested = args
            .get("model_provider")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|reference| !reference.is_empty());
        let (provider, route) = match self.viewer(requested).await {
            Ok(viewer) => viewer,
            Err(error) => return Ok(failure(error)),
        };
        let resolved = resolved_path.display().to_string();
        Ok(
            match self.ask(&*provider, &route, &resolved, question).await {
                Ok(answer) => ToolResult {
                    success: true,
                    output: answer.into(),
                    error: None,
                },
                Err(error) => failure(error),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use zeroclaw_api::model_provider::ChatResponse;

    /// A 1x1 PNG: image preparation rejects bytes it cannot decode.
    const ONE_PIXEL_PNG: [u8; 69] = [
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0xC9, 0xFE, 0x92, 0xEF, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    struct Viewer {
        vision: bool,
        seen: Mutex<Vec<Vec<ChatMessage>>>,
        tools_sent: Mutex<Vec<bool>>,
    }

    #[async_trait]
    impl ModelProvider for Viewer {
        fn supports_vision(&self) -> bool {
            self.vision
        }

        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<String> {
            Ok("unused".into())
        }

        async fn chat(
            &self,
            request: ChatRequest<'_>,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<ChatResponse> {
            self.seen.lock().unwrap().push(request.messages.to_vec());
            self.tools_sent
                .lock()
                .unwrap()
                .push(request.tools.is_some());
            Ok(ChatResponse {
                text: Some("the tail is a solid disc".into()),
                tool_calls: vec![],
                usage: None,
                reasoning_content: None,
            })
        }
    }

    impl ::zeroclaw_api::attribution::Attributable for Viewer {
        fn role(&self) -> ::zeroclaw_api::attribution::Role {
            ::zeroclaw_api::attribution::Role::Provider(
                ::zeroclaw_api::attribution::ProviderKind::Model(
                    ::zeroclaw_api::attribution::ModelProviderKind::Custom,
                ),
            )
        }
        fn alias(&self) -> &str {
            "Viewer"
        }
    }

    fn tool() -> InspectImageTool {
        InspectImageTool::new(
            Arc::new(SecurityPolicy::default()),
            Arc::new(zeroclaw_config::schema::Config::default()),
            "custom".to_string(),
            "primary".to_string(),
        )
    }

    fn route() -> Route {
        Route {
            family: "custom".into(),
            alias: "primary".into(),
            model: "viewer-model".into(),
            temperature: None,
            api_key: None,
        }
    }

    #[tokio::test]
    async fn the_image_and_the_question_are_sent_alone_and_the_answer_is_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        std::fs::write(&path, ONE_PIXEL_PNG).unwrap();
        let viewer = Viewer {
            vision: true,
            seen: Mutex::default(),
            tools_sent: Mutex::default(),
        };

        let answer = tool()
            .ask(
                &viewer,
                &route(),
                path.to_str().unwrap(),
                "Is the tail a disc?",
            )
            .await
            .unwrap();

        assert_eq!(answer, "the tail is a solid disc");
        let seen = viewer.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].len(),
            2,
            "instructions and the question, no history"
        );
        assert_eq!(seen[0][0].role, "system");
        assert!(seen[0][1].content.contains("Is the tail a disc?"));
        assert!(seen[0][1].content.contains("data:image/png;base64,"));
        assert_eq!(*viewer.tools_sent.lock().unwrap(), vec![false]);
    }

    #[tokio::test]
    async fn a_file_that_is_not_an_image_is_an_error_not_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.png");
        std::fs::write(&path, b"not an image").unwrap();
        let viewer = Viewer {
            vision: true,
            seen: Mutex::default(),
            tools_sent: Mutex::default(),
        };

        let error = tool()
            .ask(&viewer, &route(), path.to_str().unwrap(), "what is it?")
            .await
            .unwrap_err();

        assert!(error.contains("could not be loaded") || error.contains("Failed to load"));
        assert!(viewer.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn with_no_model_that_can_look_the_caller_is_told_to_ask_the_user() {
        // The default config has no provider entry for the agent and no
        // vision route.
        let error = tool().viewer(None).await.err().unwrap();
        assert!(error.contains("call ask_user"), "{error}");
        assert!(error.contains(r#"["Type another one"]"#), "{error}");
        assert!(error.contains("model_provider"));

        let error = tool().viewer(Some("custom.missing")).await.err().unwrap();
        assert!(error.contains("No configured model provider or model 'custom.missing'"));
        assert!(error.contains("call ask_user"), "{error}");
    }

    #[tokio::test]
    async fn the_user_is_offered_the_models_that_see_images_and_may_type_a_name() {
        let config: zeroclaw_config::schema::Config = toml::from_str(
            r#"
            [providers.models.custom.eyes]
            uri = "http://127.0.0.1:9/v1"
            model = "viewer-model"
            vision = true

            [providers.models.custom.text]
            uri = "http://127.0.0.1:9/v1"
            model = "text-model"
            vision = false
            "#,
        )
        .unwrap();
        let tool = InspectImageTool::new(
            Arc::new(SecurityPolicy::default()),
            Arc::new(config),
            "custom".to_string(),
            "text".to_string(),
        );

        let error = tool.viewer(None).await.err().unwrap();
        assert!(
            error.contains(r#"["custom.eyes (viewer-model)","Type another one"]"#),
            "{error}"
        );

        for typed in ["custom.eyes", "viewer-model"] {
            let (_, route) = tool.viewer(Some(typed)).await.ok().unwrap();
            assert_eq!(route.reference(), "custom.eyes");
        }
        let error = tool.viewer(Some("text-model")).await.err().unwrap();
        assert!(error.contains("cannot look at images"), "{error}");
    }

    /// The error of a text-only agent whose `[multimodal]` section is `route`.
    async fn error_with_vision_route(route: &str) -> String {
        let config: zeroclaw_config::schema::Config = toml::from_str(&format!(
            r#"
            [multimodal]
            {route}

            [providers.models.custom.eyes]
            uri = "http://127.0.0.1:9/v1"
            model = "viewer-model"
            vision = true

            [providers.models.custom.text]
            uri = "http://127.0.0.1:9/v1"
            model = "text-model"
            vision = false

            [providers.models.custom.broken]
            model = "broken-model"
            vision = true
            "#
        ))
        .unwrap();
        let tool = InspectImageTool::new(
            Arc::new(SecurityPolicy::default()),
            Arc::new(config),
            "custom".to_string(),
            "text".to_string(),
        );
        let error = tool.viewer(None).await.err().unwrap();
        assert!(
            error.contains(r#"["custom.eyes (viewer-model)","Type another one"]"#),
            "every failure offers the models that can look: {error}"
        );
        error
    }

    #[tokio::test]
    async fn a_vision_route_that_cannot_serve_is_named_with_the_reason() {
        let error = error_with_vision_route("").await;
        assert!(error.contains("no vision model is configured"), "{error}");

        for (reference, reason) in [
            ("custom.text", "(text-model) cannot look at images either"),
            ("custom.missing", "is not a configured provider"),
            ("viewer-model", "is not a configured provider"),
            ("custom.broken", "could not be built"),
        ] {
            let error =
                error_with_vision_route(&format!("vision_model_provider = \"{reference}\"")).await;
            assert!(
                error.contains(&format!("vision_model_provider '{reference}'")),
                "{error}"
            );
            assert!(error.contains(reason), "{reference}: {error}");
            assert!(!error.contains("no vision model is configured"), "{error}");
        }
    }

    #[tokio::test]
    async fn a_missing_question_is_refused_before_anything_is_read() {
        let result = tool()
            .execute(json!({"path": "/tmp/whatever.png"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("question"));
    }
}
