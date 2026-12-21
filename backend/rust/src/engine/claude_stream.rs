use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineFrame {
    Assistant {
        message: AssistantMessage,
        is_api_error_message: Option<Value>,
        error: Option<Value>,
        parent_tool_use_id: Option<String>,
    },
    StreamEvent {
        event: StreamEvent,
        parent_tool_use_id: Option<String>,
    },
    Result {
        is_error: bool,
        subtype: Option<String>,
        terminal_reason: Option<String>,
        stop_reason: Option<String>,
        usage: Option<ClaudeUsage>,
        total_cost_usd: Option<f64>,
        queued_turn_count: Option<u64>,
    },
    System {
        subtype: String,
        session_id: Option<String>,
        model: Option<Value>,
    },
    User {
        uuid: Option<String>,
        #[serde(default, rename = "isReplay")]
        is_replay: bool,
        message: Option<Value>,
    },
    ControlRequest {
        request_id: String,
        request: EngineControl,
    },
    /// Claude Code withdraws a request it no longer waits for.
    ControlCancelRequest {
        request_id: String,
    },
    RateLimitEvent,
    // Claude Code 2.1.306 sends one every 30 s while a tool runs.
    ToolProgress,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum EngineControl {
    CanUseTool {
        tool_name: Option<String>,
        input: Option<Value>,
        tool_use_id: Option<String>,
        permission_suggestions: Option<Value>,
    },
    /// A JSON-RPC message for a server the client runs in-process.
    McpMessage {
        server_name: Option<String>,
        message: Option<Value>,
    },
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
pub struct ClaudeUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
pub struct AssistantMessage {
    pub model: Option<Value>,
    pub content: Vec<Content>,
    pub usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    Text {
        text: String,
    },
    ToolUse {
        #[serde(default)]
        id: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    ContentBlockDelta {
        delta: Delta,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    TextDelta {
        text: String,
    },
    #[serde(other)]
    Other,
}
