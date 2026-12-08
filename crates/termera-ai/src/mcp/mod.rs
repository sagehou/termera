// SPDX-License-Identifier: GPL-3.0-only

//! Model Context Protocol client and server.
//!
//! The client and server speak newline-delimited JSON-RPC 2.0 over a
//! [`McpTransport`]. The server verifies a credential presented out of band,
//! serves only the tools its grant allows, and dispatches every call through the
//! shared approval and audit path. The client performs a bounded handshake,
//! validates advertised schemas, bounds every result and cancels in-flight work.

mod client;
mod jsonrpc;
mod server;
mod transport;

pub use client::{
    CLIENT_NAME, MAX_PROMPTS, MAX_RESOURCES, MAX_RESULT_BYTES, MAX_TOOLS, McpAuth, McpClient,
    McpClientConfig, McpPolicy, McpPrompt, McpResource, McpResourceContent, McpServerInfo, McpTool,
    PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, namespaced,
};
pub use jsonrpc::{
    INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, JsonRpcError, JsonRpcFrame, JsonRpcId,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, METHOD_NOT_FOUND, PARSE_ERROR,
    REQUEST_CANCELLED, UNAUTHORIZED, parse_bytes, parse_value,
};
pub use server::{
    DEFAULT_REQUEST_TIMEOUT, MAX_LISTED_TOOLS, MAX_PENDING_REQUESTS, McpServer, McpServerConfig,
    McpServerLimits, SERVER_NAME, SERVER_VERSION,
};
pub use transport::{
    DuplexTransport, LineTransport, MAX_FRAME_BYTES, McpTransport, duplex_pair, read_line,
    write_frame,
};
