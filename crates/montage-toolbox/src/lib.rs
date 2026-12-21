//! AI agent tool definitions, JSON schemas, safety tiers, live bridge protocol, and dispatch for Montage.

pub mod bridge;
pub mod tools;

pub use bridge::{
    LiveRequest, LiveResponse, MONTAGE_BRIDGE_ENV, MONTAGE_BRIDGE_FILE, MONTAGE_SERVER_NAME,
    default_bridge_endpoint_path, montage_mcp_spec, tool_safety_catalog,
};
pub use tools::{ToolDef, ToolOutput, ToolboxError, all_tools, dispatch_tool};
