//! Model Context Protocol server frontend for Montage (`montage-mcp` and `montage-mcp --live`).

use std::path::PathBuf;
use std::sync::Arc;

use atelier_bridge::{
    BridgeEndpoint, CONNECT_TIMEOUT, PRESENCE_TIMEOUT, REQUEST_TIMEOUT, ToolSafety, send_request,
};
use montage_session::{RenderEngine, Session};
use montage_toolbox::{
    LiveRequest, LiveResponse, ToolDef, all_tools, default_bridge_endpoint_path, dispatch_tool,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, ServiceExt};
use tokio::sync::Mutex;

#[derive(Clone)]
enum ServerMode {
    Live {
        endpoint_path: PathBuf,
        client_id: String,
    },
    Standalone {
        state: Arc<Mutex<StandaloneState>>,
    },
}

struct StandaloneState {
    session: Session,
    renderer: RenderEngine,
}

#[derive(Clone)]
struct MontageMcp {
    mode: ServerMode,
}

impl MontageMcp {
    fn annotations(def: &ToolDef) -> ToolAnnotations {
        match def.safety {
            ToolSafety::ReadOnly => ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .open_world(false),
            ToolSafety::ReversibleEdit => ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .open_world(false),
            ToolSafety::ExternalOrDisk => ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .open_world(true),
        }
    }
}

impl ServerHandler for MontageMcp {
    fn get_info(&self) -> ServerConfig {
        let mut config = ServerConfig::default();
        config.server_info = Implementation::new("montage-mcp", env!("CARGO_PKG_VERSION"));
        config.capabilities = ServerCapabilities::builder().enable_tools().build();
        config.instructions = Some(
            "Montage AI video editor MCP server. Use inspect_project/inspect_timeline to read state, preview_frame/contact_sheet to visually inspect frames, and timeline tools to edit non-destructively with Undo support."
                .to_string(),
        );
        config
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = all_tools()
            .into_iter()
            .map(|def| {
                let schema = def
                    .input_schema
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                Tool::new(def.name, def.description, schema).annotate(Self::annotations(&def))
            })
            .collect();

        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let args = serde_json::Value::Object(request.arguments.clone().unwrap_or_default());

        match &self.mode {
            ServerMode::Live {
                endpoint_path,
                client_id,
            } => {
                let endpoint_path = endpoint_path.clone();
                let client_id = client_id.clone();
                let reply = tokio::task::spawn_blocking(move || {
                    let endpoint = BridgeEndpoint::read_from_for("Montage", &endpoint_path)?;
                    let req = LiveRequest::CallTool {
                        tool: name,
                        arguments: args,
                        client_id: Some(client_id),
                        client_name: Some("MCP Client".to_string()),
                    };
                    send_request::<LiveRequest, LiveResponse>(
                        &endpoint,
                        req,
                        CONNECT_TIMEOUT,
                        REQUEST_TIMEOUT,
                    )
                })
                .await
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;

                match reply {
                    Ok(LiveResponse::ToolOk {
                        text,
                        image_png_base64,
                    }) => {
                        let mut blocks = vec![ContentBlock::text(text)];
                        if let Some(b64) = image_png_base64 {
                            blocks.push(ContentBlock::image(b64, "image/png"));
                        }
                        Ok(CallToolResult::success(blocks).into())
                    }
                    Ok(LiveResponse::Ack) => {
                        Ok(CallToolResult::success(vec![ContentBlock::text("ok")]).into())
                    }
                    Ok(LiveResponse::Error { message, .. }) => {
                        Ok(CallToolResult::error(vec![ContentBlock::text(message)]).into())
                    }
                    Err(err) => Ok(CallToolResult::error(vec![ContentBlock::text(err)]).into()),
                }
            }
            ServerMode::Standalone { state } => {
                let state = Arc::clone(state);
                let result = tokio::task::spawn_blocking(move || {
                    let mut guard = state.blocking_lock();
                    let StandaloneState { session, renderer } = &mut *guard;
                    dispatch_tool(session, renderer, &name, args)
                })
                .await
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;

                match result {
                    Ok(output) => {
                        let mut blocks = vec![ContentBlock::text(output.text)];
                        if let Some(b64) = output.image_png_base64 {
                            blocks.push(ContentBlock::image(b64, "image/png"));
                        }
                        Ok(CallToolResult::success(blocks).into())
                    }
                    Err(err) => {
                        Ok(CallToolResult::error(vec![ContentBlock::text(err.to_string())]).into())
                    }
                }
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();

    let live_mode = args.iter().any(|a| a == "--live")
        || std::env::var("MONTAGE_MCP_MODE")
            .map(|v| v.eq_ignore_ascii_case("live"))
            .unwrap_or(false);

    let server = if live_mode {
        let endpoint_path = flag_value(&args, "--bridge-file")
            .map(PathBuf::from)
            .unwrap_or_else(default_bridge_endpoint_path);
        let client_id = format!("montage-mcp-{}", std::process::id());

        // Best-effort initial heartbeat if Montage is already running.
        if let Ok(ep) = BridgeEndpoint::read_from_for("Montage", &endpoint_path) {
            let _ = send_request::<LiveRequest, LiveResponse>(
                &ep,
                LiveRequest::Heartbeat {
                    client_id: client_id.clone(),
                    client_name: "MCP Client".to_string(),
                },
                CONNECT_TIMEOUT,
                PRESENCE_TIMEOUT,
            );
        }

        MontageMcp {
            mode: ServerMode::Live {
                endpoint_path,
                client_id,
            },
        }
    } else {
        let session = if let Some(project_path) = flag_value(&args, "--project") {
            Session::open(&project_path)?
        } else {
            Session::new("Untitled")
        };
        MontageMcp {
            mode: ServerMode::Standalone {
                state: Arc::new(Mutex::new(StandaloneState {
                    session,
                    renderer: RenderEngine::new(None),
                })),
            },
        }
    };

    let service = server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}
