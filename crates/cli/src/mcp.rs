//! A small MCP server on stdin/stdout. Claude Code starts it for each of sippy's
//! sessions; every call goes through the bridge to sippy, which decides. When sippy
//! cannot be reached, a permission question is answered with "deny".

use anyhow::{Context, Result};
use serde_json::{Value, json};
use sippy_agents::bridge;
use std::{collections::HashMap, path::PathBuf, process::ExitCode};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, stdin, stdout},
    sync::mpsc,
    task::AbortHandle,
};

fn tool(name: &str, about: &str, required: &[&str], properties: Value) -> Value {
    json!({"name": name, "description": about, "inputSchema": {
        "type": "object", "properties": properties, "required": required,
    }})
}

/// The list only informs the agent. What a session may really do is checked by sippy.
fn tools(role: &str) -> Vec<Value> {
    let mut all = vec![tool(
        "approve",
        "Asks the user for permission. Called by Claude Code itself, never by you.",
        &[],
        json!({"tool_name": {"type": "string"}, "input": {"type": "object"}, "tool_use_id": {"type": "string"}}),
    )];
    let task = json!({"type": "integer", "description": "The task's number, e.g. 3 for T3"});
    if role == "brain" {
        all.extend([
            tool(
                "task_create",
                "Gives a piece of work to a separate Claude Code session with its own copy of the repository. \
                 Returns at once; you are told later how it went.",
                &["title", "prompt"],
                json!({
                    "title": {"type": "string", "description": "At most 60 characters; becomes the commit message"},
                    "prompt": {"type": "string", "description": "Everything the worker needs: goal, files, limits, when it is done. It does not see this conversation."},
                    "follow_up": {"type": "boolean", "description": "True only if you must act on the result yourself. Otherwise the user is told directly, which saves their quota."},
                }),
            ),
            tool("task_list", "The state of all open tasks.", &[], json!({})),
            tool("task_report", "What a task's worker reported, with the result of the checks.", &["task"], json!({"task": task})),
            tool("task_diff", "The changes a task made.", &["task"], json!({"task": task})),
            tool(
                "task_message",
                "Tells a task's worker something: an answer, a correction, more work. Works during and after its work.",
                &["task", "text"],
                json!({"task": task, "text": {"type": "string"}}),
            ),
            tool("task_stop", "Stops a task. Its changes are kept.", &["task"], json!({"task": task})),
            tool(
                "task_merge",
                "Asks the user to merge a finished task into their branch, and waits for the answer.",
                &["task"],
                json!({"task": task}),
            ),
        ]);
    }
    if role == "worker" {
        all.push(tool(
            "check",
            "Runs the project's checks (tests) on your changes in sippy's sandbox and returns the output. \
             Needs no permission.",
            &[],
            json!({}),
        ));
        all.push(tool(
            "setup",
            "Brings the packages the project's own list names (package.json, Cargo.toml, ...), after you \
             changed that list. Your commands have no internet, this has. Asks the user, so it may take long.",
            &[],
            json!({}),
        ));
        all.push(tool(
            "report",
            "Reports the result of your task. Call it once, at the very end, then stop.",
            &["status", "summary"],
            json!({
                "status": {"type": "string", "enum": ["done", "question"], "description": "question: you cannot go on without an answer"},
                "summary": {"type": "string", "description": "What changed and why, or your question. At most 10 lines."},
            }),
        ));
    }
    all
}

pub async fn serve() -> Result<ExitCode> {
    let socket =
        PathBuf::from(std::env::var_os(bridge::SOCKET_ENV).context("only for use by Claude Code")?);
    let token = std::env::var(bridge::TOKEN_ENV).context("no token")?;
    let tools = tools(&std::env::var(bridge::ROLE_ENV).unwrap_or_default());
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
            "tools/list" => reply(json!({"tools": tools})),
            "tools/call" if tools.iter().any(|t| t["name"] == params["name"]) => {
                open.retain(|_, h| !h.is_finished());
                let (socket, token, tx) = (socket.clone(), token.clone(), tx.clone());
                let name = params["name"].as_str().unwrap_or_default().to_owned();
                let (key, args) = (id.to_string(), params["arguments"].clone());
                let task = tokio::task::spawn_local(async move {
                    // Claude Code wants exactly one text block and no `structuredContent`.
                    let block = |text: String| json!([{"type": "text", "text": text}]);
                    let result = match bridge::ask(&socket, &token, &name, args).await {
                        Ok(Value::String(text)) => json!({"content": block(text)}),
                        Ok(v) if v["error"].is_string() => {
                            json!({"content": block(v["error"].as_str().unwrap_or_default().into()), "isError": true})
                        }
                        Ok(v) => json!({"content": block(v.to_string())}),
                        Err(e) if name == "approve" => {
                            let deny = json!({"behavior": "deny", "message": format!("No answer from sippy: {e:#}")});
                            json!({"content": block(deny.to_string())})
                        }
                        Err(e) => {
                            json!({"content": block(format!("No answer from sippy: {e:#}")), "isError": true})
                        }
                    };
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
                let error = json!({"code": -32601, "message": format!("unknown method or tool: {}", params["name"].as_str().unwrap_or(other))});
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "error": error}));
            }
            _ => {}
        }
    }
    Ok(ExitCode::SUCCESS)
}
