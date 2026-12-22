//! A very small MCP server on stdin/stdout: one tool, which passes Claude Code's
//! permission questions on to sippy. Whatever goes wrong, the answer is "deny".

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sippy_agents::bridge;
use std::{collections::HashMap, path::PathBuf, process::ExitCode};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, stdin, stdout},
    sync::mpsc,
    task::AbortHandle,
};

pub async fn serve() -> Result<ExitCode> {
    let socket =
        PathBuf::from(std::env::var_os(bridge::SOCKET_ENV).context("only for use by Claude Code")?);
    let token = std::env::var(bridge::TOKEN_ENV).context("no token")?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    tokio::task::spawn_local(async move {
        let mut out = stdout();
        while let Some(v) = rx.recv().await {
            if out.write_all(format!("{v}\n").as_bytes()).await.is_err()
                || out.flush().await.is_err()
            {
                return;
            }
        }
    });
    let mut open: HashMap<String, AbortHandle> = HashMap::new();
    let mut lines = BufReader::new(stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let params = &msg["params"];
        let id = msg["id"].clone();
        let reply = |result: Value| {
            let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
        };
        match msg["method"].as_str().unwrap_or_default() {
            "initialize" => reply(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "sippy", "version": env!("CARGO_PKG_VERSION")},
            })),
            "ping" => reply(json!({})),
            "tools/list" => reply(json!({"tools": [{
                "name": "approve",
                "description": "Asks the user for permission. Called by Claude Code itself.",
                "inputSchema": {"type": "object", "properties": {
                    "tool_name": {"type": "string"},
                    "input": {"type": "object"},
                    "tool_use_id": {"type": "string"},
                }},
            }]})),
            "tools/call" if params["name"] == "approve" => {
                open.retain(|_, h| !h.is_finished());
                let (socket, token, tx) = (socket.clone(), token.clone(), tx.clone());
                let (key, args) = (id.to_string(), params["arguments"].clone());
                let task = tokio::task::spawn_local(async move {
                    let answer = bridge::ask(&socket, &token, args).await.unwrap_or_else(
                        |e| json!({"behavior": "deny", "message": format!("No answer from sippy: {e:#}")}),
                    );
                    // Claude Code wants exactly one text block and no `structuredContent`.
                    let result = json!({"content": [{"type": "text", "text": answer.to_string()}]});
                    let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                });
                open.insert(key, task.abort_handle());
            }
            // Ending the task closes its connection, which takes the question back.
            "notifications/cancelled" => {
                if let Some(h) = open.remove(&params["requestId"].to_string()) {
                    h.abort();
                }
            }
            other if !id.is_null() => {
                let error = json!({"code": -32601, "message": format!("unknown method {other}")});
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "error": error}));
            }
            _ => {}
        }
    }
    Ok(ExitCode::SUCCESS)
}
