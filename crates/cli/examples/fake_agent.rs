//! Imitates `claude -p`, `codex app-server` and `agy acp` for the tests: same messages,
//! no network, no quota. Words in the prompt choose what happens (see `Fake::turn`).

use serde_json::{Value, json};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines, Stdin, stdin},
    signal::unix::{Signal, SignalKind, signal},
    time::{Instant, timeout},
};

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Claude,
    Codex,
    Agy,
}

struct Fake {
    kind: Kind,
    args: Vec<String>,
    lines: Lines<BufReader<Stdin>>,
    int: Signal,
    /// Like the real Claude: after SIGINT it finishes the turn and ends.
    quit: bool,
    session: String,
    turn: u32,
    next: u64,
    /// Prompts that came while a turn ran.
    later: Vec<Value>,
    /// Ids of messages read in the middle of a turn: Claude names them in the result.
    steered: Vec<Value>,
}

enum End {
    Done,
    Cancelled,
    Failed,
}

fn say(v: &Value) {
    use std::io::Write;
    let mut o = std::io::stdout().lock();
    // The reader may be gone; the real programs then end too.
    if writeln!(o, "{v}").and_then(|()| o.flush()).is_err() {
        std::process::exit(1);
    }
}

/// Everything a test wants to set or see is a file in the working folder.
/// The daemon's tests keep it elsewhere, because there the working folder is what is tested.
fn state(session: &str) -> PathBuf {
    let dir = std::env::var_os("FAKE_STATE").map(PathBuf::from).unwrap_or_default();
    dir.join(format!("{session}.state"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let kind = match args.first().map(String::as_str) {
        Some("--version") => return println!("fake 1.0"),
        // Of what the real one answers, only what sippy looks at.
        Some("auth") => {
            let on = !state("no-login").exists();
            return println!("{}", json!({"loggedIn": on, "email": "person@example.org"}));
        }
        Some("--help") if state("old").exists() => return println!("--model --resume -p"),
        Some("--help") => return println!("{} --model", sippy_agents::CLAUDE_FLAGS.join(" ")),
        Some("-p") => Kind::Claude,
        Some("app-server") => Kind::Codex,
        Some("acp") => Kind::Agy,
        _ => panic!("unknown arguments: {args:?}"),
    };
    let int = signal(SignalKind::interrupt()).unwrap();
    let lines = BufReader::new(stdin()).lines();
    let mut f = Fake {
        kind,
        args,
        lines,
        int,
        quit: false,
        session: String::new(),
        turn: 0,
        next: 100,
        later: Vec::new(),
        steered: Vec::new(),
    };
    if kind == Kind::Claude {
        f.session = f.arg("--resume").or_else(|| f.arg("--session-id")).expect("no session id");
        if f.arg("--resume").is_some() && !state(&f.session).exists() {
            eprintln!("No conversation found with session ID: {}", f.session);
            std::process::exit(1);
        }
    }
    loop {
        let msg = if f.later.is_empty() {
            match f.lines.next_line().await.unwrap() {
                Some(l) => serde_json::from_str(&l).unwrap(),
                None => {
                    // The word "linger": this process takes its time to end.
                    if f.args.iter().any(|a| a == "linger") {
                        tokio::time::sleep(Duration::from_millis(700)).await;
                    }
                    return;
                }
            }
        } else {
            f.later.remove(0)
        };
        f.handle(msg).await;
    }
}

impl Fake {
    fn arg(&self, name: &str) -> Option<String> {
        self.args.iter().position(|a| a == name).map(|i| self.args[i + 1].clone())
    }

    async fn handle(&mut self, m: Value) {
        let id = m["id"].clone();
        let reply = |r: Value| say(&json!({"jsonrpc": "2.0", "id": id, "result": r}));
        let p = &m["params"];
        match m["method"].as_str().unwrap_or("") {
            "" if interrupt(&m) => {}
            "" if self.kind == Kind::Claude => {
                assert_eq!(m["type"], "user");
                let prompt = m["message"]["content"].as_str().unwrap().to_owned();
                say(
                    &json!({"type":"system","subtype":"init","session_id":self.session,"model":"fake-model","claude_code_version":"0.0.0"}),
                );
                self.run_turn(&prompt, &m["uuid"]).await;
            }
            "initialize" if self.kind == Kind::Codex => {
                reply(json!({"userAgent": "sippy/1.2.3 (Fake)"}))
            }
            "initialize" => reply(json!({
                "protocolVersion": 1, "agentInfo": {"name": "fake", "version": "1.2.3"},
                "agentCapabilities": {"loadSession": true, "sessionCapabilities": {"resume": {}}},
            })),
            "account/read" => {
                let account = if state("no-login").exists() {
                    Value::Null
                } else {
                    json!({"type": "chatgpt"})
                };
                reply(json!({"account": account, "requiresOpenaiAuth": true}));
            }
            "thread/start" | "session/new" | "thread/resume" | "session/resume" => {
                let old = p["threadId"].as_str().or(p["sessionId"].as_str());
                if let Some(old) = old
                    && !state(old).exists()
                {
                    say(
                        &json!({"id": id, "error": {"code": -32600, "message": format!("no session {old}")}}),
                    );
                    return;
                }
                self.session =
                    old.map_or_else(|| format!("fake-{}", std::process::id()), Into::into);
                reply(json!({
                    "thread": {"id": self.session}, "model": "fake-model", "sessionId": self.session,
                    "models": {"currentModelId": "fake-model", "availableModels": [{"modelId": "fake-model"}]},
                    "modes": {"availableModes": [{"id": "default"}, {"id": "accept-edits"}]},
                }));
            }
            "session/set_mode" => reply(json!({})),
            "turn/start" => {
                self.turn += 1;
                let turn = json!({"id": format!("t{}", self.turn), "status": "inProgress"});
                reply(json!({"turn": turn}));
                say(&json!({"method": "turn/started", "params": {"turn": turn}}));
                let prompt = p["input"][0]["text"].as_str().unwrap().to_owned();
                self.run_turn(&prompt, &id).await;
            }
            "session/prompt" => {
                let prompt = p["prompt"][0]["text"].as_str().unwrap().to_owned();
                self.run_turn(&prompt, &id).await;
            }
            "initialized" | "session/cancel" | "" => {}
            other => say(
                &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("fake: no {other}")}}),
            ),
        }
    }

    async fn run_turn(&mut self, prompt: &str, id: &Value) {
        if std::env::var_os("FAKE_STATE").is_some() && !state(&self.session).exists() {
            std::fs::write(state(&self.session), "").unwrap();
        }
        let end = self.turn(prompt).await;
        match self.kind {
            Kind::Claude => {
                let (sub, err) = match end {
                    End::Done => ("success", false),
                    End::Failed => ("success", true),
                    End::Cancelled => ("error_during_execution", true),
                };
                let mut uuids = std::mem::take(&mut self.steered);
                uuids.push(id.clone());
                say(&json!({
                    "type": "result", "subtype": sub, "user_message_uuids": uuids, "is_error": err, "result": "limit reached",
                    "user_message_uuid": id, "session_id": self.session,
                    "usage": {"input_tokens": 1, "cache_read_input_tokens": 9, "output_tokens": 5},
                }));
                if self.quit {
                    std::process::exit(0);
                }
            }
            Kind::Codex => {
                let status = ["completed", "interrupted", "failed"][end as usize];
                say(
                    &json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"last":{"inputTokens":10,"outputTokens":5,"cachedInputTokens":9}}}}),
                );
                say(
                    &json!({"method":"turn/completed","params":{"turn":{"id":format!("t{}", self.turn),"status":status,
                    "error":{"message":"limit reached","codexErrorInfo":"usageLimitExceeded"}}}}),
                );
            }
            Kind::Agy => {
                if matches!(end, End::Failed) {
                    say(
                        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"limit reached"}}),
                    );
                } else {
                    let stop = if matches!(end, End::Cancelled) { "cancelled" } else { "end_turn" };
                    say(
                        &json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":stop,"usage":{"inputTokens":10,"outputTokens":5}}}),
                    );
                }
            }
        }
    }

    async fn turn(&mut self, prompt: &str) -> End {
        // What sippy adds to a prompt is no command.
        let (prompt, added) = prompt.split_once("\n\n[sippy]").unwrap_or((prompt, ""));
        let (word, rest) = prompt.split_once(' ').unwrap_or((prompt, ""));
        match word {
            "script" => {
                for part in rest.split(" ; ") {
                    match Box::pin(self.turn(part)).await {
                        End::Done => {}
                        other => return other,
                    }
                }
            }
            "lots" => {
                for _ in 0..rest.parse().unwrap() {
                    self.tool("ls");
                }
            }
            "added" => self.text(added),
            "args" => self.text(&self.args.join(" ")),
            "write" => {
                let (file, text) = rest.split_once(' ').unwrap();
                if let Some(dir) = PathBuf::from(file).parent() {
                    std::fs::create_dir_all(dir).unwrap();
                }
                std::fs::write(file, format!("{text}\n")).unwrap();
            }
            "sh" => {
                let out = std::process::Command::new("sh").args(["-c", rest]).output().unwrap();
                self.text(&String::from_utf8_lossy(&out.stdout));
            }
            "call" => {
                let (name, args) = rest.split_once(' ').unwrap_or((rest, "{}"));
                let args = serde_json::from_str(args).unwrap();
                let name = format!("mcp__sippy__{name}");
                let call = call_mcp(self.arg("--mcp-config"), &name, args);
                let answer = tokio::select! {
                    _ = self.stopped() => return End::Cancelled,
                    a = call => a,
                };
                self.text(&answer);
            }
            // What to do when sippy asks for a correction.
            "onfix" => std::fs::write(state(&self.session), rest).unwrap(),
            "The" | "These" => {
                let todo = std::fs::read_to_string(state(&self.session)).unwrap_or_default();
                return Box::pin(self.turn(&format!("script {todo}"))).await;
            }
            "echo" => self.text(rest),
            "linger" => self.args.push("linger".into()),
            "tool" => {
                self.tool("ls -la");
                self.text("done");
            }
            // "boxed" stays in Claude's sandbox, "ask" wants to leave it.
            "ask" | "boxed" => match self.permission(rest, word == "boxed").await {
                Some(a) => self.text(&a),
                None => return End::Cancelled,
            },
            "slow" => match self.wait(Duration::from_secs(30)).await {
                None => return End::Cancelled,
                Some(steer) => self.text(&format!("steered: {steer}")),
            },
            "offline" => {
                say(&json!({"type":"assistant","error":"server_error","message":{"content":[]}}));
                return End::Failed;
            }
            "limit" => {
                if self.kind == Kind::Claude {
                    say(&json!({"type":"assistant","error":"rate_limit","message":{"content":[]}}));
                }
                return End::Failed;
            }
            "die" => {
                use std::io::Write;
                self.delta("half");
                print!("{{\"type\":\"assis");
                std::io::stdout().flush().unwrap();
                eprintln!("fake: \x1b[31mcrashed");
                std::process::exit(3);
            }
            "garbage" => {
                println!(
                    "this is not JSON\n\n[]\n42\n{{\"type\":\"from_the_future\",\"method\":\"x/y\"}}"
                );
                self.text("survived");
            }
            "big" => {
                println!("\"{}\"", "x".repeat(17 * 1024 * 1024));
                self.text("survived");
            }
            "flood" => {
                for _ in 0..50_000 {
                    self.delta("0123456789");
                }
            }
            // Ends right after much output that cannot be joined.
            "lastwords" => {
                for _ in 0..5000 {
                    self.tool("ls");
                }
                self.text("the end");
                std::process::exit(0);
            }
            // A program in the background that keeps our stdout open.
            "orphan" => {
                let child = std::process::Command::new("sleep").arg("300").spawn().unwrap();
                self.text(&child.id().to_string());
                std::process::exit(0);
            }
            "deaf" => {
                let mut term = signal(SignalKind::terminate()).unwrap();
                self.text("deaf");
                loop {
                    term.recv().await;
                }
            }
            "remember" => {
                std::fs::write(state(&self.session), rest).unwrap();
                self.text("ok");
            }
            "recall" => self
                .text(&std::fs::read_to_string(state(&self.session)).unwrap_or("nothing".into())),
            _ => self.text("?"),
        }
        End::Done
    }

    fn delta(&self, t: &str) {
        say(&match self.kind {
            Kind::Claude => {
                json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":t}}})
            }
            Kind::Codex => json!({"method":"item/agentMessage/delta","params":{"delta":t}}),
            Kind::Agy => {
                json!({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":t}}}})
            }
        });
    }

    fn text(&self, t: &str) {
        let half = t.char_indices().nth(t.chars().count() / 2).map_or(0, |(i, _)| i);
        self.delta(&t[..half]);
        self.delta(&t[half..]);
        match self.kind {
            Kind::Claude => {
                say(&json!({"type":"assistant","message":{"content":[{"type":"text","text":t}]}}))
            }
            Kind::Codex => say(
                &json!({"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m","text":t}}}),
            ),
            Kind::Agy => {}
        }
    }

    fn tool(&self, cmd: &str) {
        match self.kind {
            Kind::Claude => {
                say(
                    &json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"x","name":"Bash","input":{"command":cmd}}]}}),
                );
                say(
                    &json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"x","is_error":false}]}}),
                );
            }
            Kind::Codex => {
                say(
                    &json!({"method":"item/started","params":{"item":{"type":"commandExecution","id":"x","command":cmd,"status":"inProgress"}}}),
                );
                say(
                    &json!({"method":"item/completed","params":{"item":{"type":"commandExecution","id":"x","command":cmd,"status":"completed"}}}),
                );
            }
            Kind::Agy => {
                say(
                    &json!({"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"x","title":"t","kind":"execute","status":"pending","rawInput":{"command":cmd}}}}),
                );
                say(
                    &json!({"method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"x","status":"completed"}}}),
                );
            }
        }
    }

    /// Waits. `None` when the turn was cancelled, otherwise what arrived meanwhile.
    async fn wait(&mut self, time: Duration) -> Option<String> {
        let end = Instant::now() + time;
        loop {
            tokio::select! {
                _ = self.int.recv(), if self.kind == Kind::Claude => {
                    self.quit = true;
                    return None;
                }
                line = timeout(end - Instant::now(), self.lines.next_line()) => {
                    // Like the real ones: a closed stdin ends the program after the turn.
                    let Ok(line) = line else { return Some(String::new()) };
                    let Some(line) = line.unwrap() else { return Some("input closed".into()) };
                    let m: Value = serde_json::from_str(&line).unwrap();
                    match m["method"].as_str().unwrap_or("") {
                        "turn/interrupt" => {
                            say(&json!({"id": m["id"], "result": {}}));
                            return None;
                        }
                        "session/cancel" => return None,
                        "turn/steer" => {
                            say(&json!({"id": m["id"], "result": {}}));
                            return m["params"]["input"][0]["text"].as_str().map(Into::into);
                        }
                        "" if interrupt(&m) => return None,
                        "" if self.kind == Kind::Claude => {
                            let steer = m["message"]["content"].as_str().unwrap().to_owned();
                            self.steered.push(m["uuid"].clone());
                            return Some(steer);
                        }
                        _ => self.later.push(m),
                    }
                }
            }
        }
    }

    /// Claude only. Ends when somebody stops the turn.
    async fn stopped(&mut self) {
        loop {
            tokio::select! {
                _ = self.int.recv() => {
                    self.quit = true;
                    return;
                }
                line = self.lines.next_line() => match line.unwrap() {
                    Some(l) => {
                        let m: Value = serde_json::from_str(&l).unwrap();
                        if interrupt(&m) {
                            return;
                        }
                        self.later.push(m);
                    }
                    None => std::future::pending().await,
                },
            }
        }
    }

    async fn permission(&mut self, cmd: &str, boxed: bool) -> Option<String> {
        if self.kind == Kind::Claude {
            let tool = self.arg("--permission-prompt-tool");
            let ask = ask_mcp(self.arg("--mcp-config"), tool, cmd, boxed);
            return tokio::select! {
                _ = self.stopped() => None,
                a = ask => Some(a),
            };
        }
        self.next += 1;
        let id = self.next;
        say(&if self.kind == Kind::Codex {
            json!({"id":id,"method":"item/commandExecution/requestApproval","params":{"itemId":"x","command":cmd}})
        } else {
            json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{
                "toolCall":{"toolCallId":"x","title":"Run","kind":"execute","rawInput":{"command":cmd}},
                "options":[{"optionId":"A","kind":"allow_always"},{"optionId":"o","kind":"allow_once"},{"optionId":"r","kind":"reject_once"}]}})
        });
        loop {
            let m: Value = serde_json::from_str(&self.lines.next_line().await.unwrap()?).unwrap();
            if m["method"] == "session/cancel" || m["method"] == "turn/interrupt" {
                return None;
            }
            if m["id"] == id {
                let r = &m["result"];
                return Some(if r["decision"] == "accept" || r["outcome"]["optionId"] == "o" {
                    "allowed".into()
                } else {
                    "denied".into()
                });
            }
            self.later.push(m);
        }
    }
}

/// What Claude Code does with `--permission-prompt-tool`: start the MCP server, call it.
async fn ask_mcp(config: Option<String>, tool: Option<String>, cmd: &str, boxed: bool) -> String {
    if config.is_none() {
        return "denied: nobody to ask".into();
    }
    let mut args = json!({"tool_name": "Bash", "input": {"command": cmd}, "tool_use_id": "x"});
    if !boxed {
        args["input"]["dangerouslyDisableSandbox"] = json!(true);
    }
    let answer = call_mcp(config, &tool.unwrap(), args).await;
    let d: Value = serde_json::from_str(&answer).unwrap();
    if d["behavior"] == "allow" {
        "allowed".into()
    } else {
        format!("denied: {}", d["message"].as_str().unwrap())
    }
}

/// Answers, as the real one does, when the message asks to stop the turn.
fn interrupt(m: &Value) -> bool {
    let yes = m["type"] == "control_request" && m["request"]["subtype"] == "interrupt";
    if yes {
        let answer = json!({"subtype": "success", "request_id": m["request_id"]});
        say(&json!({"type": "control_response", "response": answer}));
    }
    yes
}

async fn call_mcp(config: Option<String>, tool: &str, args: Value) -> String {
    let config = std::fs::read_to_string(config.unwrap()).unwrap();
    let config: Value = serde_json::from_str(&config).unwrap();
    let (server, name) = tool.strip_prefix("mcp__").unwrap().split_once("__").unwrap();
    let s = &config["mcpServers"][server];
    let mut child = tokio::process::Command::new(s["command"].as_str().unwrap())
        .args(s["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()))
        .envs(s["env"].as_object().unwrap().iter().map(|(k, v)| (k, v.as_str().unwrap())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut answer = Value::Null;
    for (m, p) in [
        ("initialize", json!({"protocolVersion": "2025-11-25"})),
        ("tools/list", json!({})),
        ("tools/call", json!({"name": name, "arguments": args})),
    ] {
        let call = json!({"jsonrpc": "2.0", "id": m, "method": m, "params": p});
        w.write_all(format!("{call}\n").as_bytes()).await.unwrap();
        answer = serde_json::from_str(&r.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(answer["id"], m);
    }
    if let Some(e) = answer["error"]["message"].as_str() {
        return format!("error: {e}");
    }
    let content = answer["result"]["content"].as_array().unwrap();
    assert!(content.len() == 1 && answer["result"].get("structuredContent").is_none());
    let text = content[0]["text"].as_str().unwrap();
    if answer["result"]["isError"] == true { format!("error: {text}") } else { text.into() }
}
