//! Codex: `codex app-server`, JSON-RPC over stdio (without the `jsonrpc` field).

use crate::driver::*;
use serde_json::{Value, json};
use sippy_core::{
    Access, ApprovalRequest, Command, Decision, Event, FailKind, Outcome, Usage, summarize,
};
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, PartialEq)]
enum Asked {
    Initialize,
    Account,
    Thread,
    Turn,
    Steer,
    /// Why something was refused. Worth nothing once the turn is over.
    Reason,
    Interrupt,
}

#[derive(PartialEq)]
enum Turn {
    Idle,
    /// `turn/start` was sent with this request id; the turn's own id is not known yet.
    Starting(u64),
    Running(String),
}

pub struct Codex {
    cwd: String,
    access: Access,
    model: Option<String>,
    resume: Option<String>,
    /// Only check that the program answers and is logged in.
    probe: bool,
    next_id: u64,
    asked: HashMap<u64, (Asked, String)>,
    thread: Option<String>,
    broken: Option<Outcome>,
    turn: Turn,
    queue: VecDeque<String>,
    /// Interrupt as soon as the turn id is known.
    interrupt_soon: bool,
    /// Approval id → (request id, method, params).
    approvals: HashMap<String, (Value, String, Value)>,
    /// Paths of file changes, by item: the approval request itself does not name them.
    changes: HashMap<String, Value>,
    usage: Usage,
    version: Option<String>,
}

impl Codex {
    pub fn new(
        cwd: String,
        access: Access,
        model: Option<String>,
        resume: Option<String>,
        probe: bool,
    ) -> Self {
        Self {
            cwd,
            access,
            model,
            resume,
            probe,
            next_id: 0,
            asked: HashMap::new(),
            thread: None,
            broken: None,
            turn: Turn::Idle,
            queue: VecDeque::new(),
            interrupt_soon: false,
            approvals: HashMap::new(),
            changes: HashMap::new(),
            usage: Usage::default(),
            version: None,
        }
    }

    fn ask(&mut self, what: Asked, method: &str, params: Value, note: String, out: &mut Out) {
        self.next_id += 1;
        self.asked.insert(self.next_id, (what, note));
        out.push(Action::Write(json!({"id": self.next_id, "method": method, "params": params})));
    }

    /// The session cannot work: every waiting and future prompt fails with this reason.
    fn give_up(&mut self, kind: FailKind, message: String, out: &mut Out) {
        emit(out, Event::Warning(message.clone()));
        self.broken = Some(failed(kind, message));
        self.next_turn(out);
        out.push(Action::Close);
    }

    fn next_turn(&mut self, out: &mut Out) {
        if let Some(outcome) = &self.broken {
            for _ in self.queue.drain(..) {
                done(out, outcome.clone(), Usage::default(), false);
            }
            return;
        }
        let (Some(thread), Turn::Idle) = (self.thread.clone(), &self.turn) else { return };
        let Some(prompt) = self.queue.pop_front() else { return };
        let params = json!({"threadId": thread, "input": [{"type": "text", "text": prompt}]});
        self.ask(Asked::Turn, "turn/start", params, String::new(), out);
        self.turn = Turn::Starting(self.next_id);
    }

    fn interrupt(&mut self, out: &mut Out) {
        match &self.turn {
            Turn::Idle => {}
            Turn::Starting(_) => self.interrupt_soon = true,
            Turn::Running(turn) => {
                let params = json!({"threadId": self.thread, "turnId": turn});
                self.ask(Asked::Interrupt, "turn/interrupt", params, String::new(), out);
            }
        }
    }

    fn end_turn(&mut self, outcome: Outcome, out: &mut Out) {
        self.turn = Turn::Idle;
        self.interrupt_soon = false;
        self.changes.clear();
        for (id, _) in self.approvals.drain() {
            emit(out, Event::ApprovalGone { id });
        }
        let more = !self.queue.is_empty();
        done(out, outcome, std::mem::take(&mut self.usage), more);
        self.next_turn(out);
    }

    fn on_reply(&mut self, id: u64, what: Asked, note: String, msg: &Value, out: &mut Out) {
        // The turn can be over, and the next one started, before this reply is read.
        if what == Asked::Turn && self.turn != Turn::Starting(id) {
            return;
        }
        if let Some(error) = msg.get("error") {
            let message =
                format!("Codex: {}", owned(error, "message").unwrap_or_else(|| error.to_string()));
            match what {
                Asked::Initialize | Asked::Account | Asked::Thread => {
                    self.give_up(FailKind::Other, message, out)
                }
                Asked::Turn => self.end_turn(failed(FailKind::Other, message), out),
                // The turn ended before the message arrived: make it the next prompt.
                Asked::Steer => {
                    self.queue.push_front(note);
                    self.next_turn(out);
                }
                Asked::Reason | Asked::Interrupt => {}
            }
            return;
        }
        let result = &msg["result"];
        match what {
            Asked::Initialize => {
                // "sippy/0.179.0 (…)": our name, Codex's version.
                self.version = owned(result, "userAgent")
                    .and_then(|s| Some(s.split_once('/')?.1.split(' ').next()?.to_owned()));
                out.push(Action::Write(json!({"method": "initialized"})));
                self.ask(Asked::Account, "account/read", json!({}), String::new(), out);
            }
            Asked::Account => {
                // Without a login a thread still starts, and only its first turn fails.
                if result["account"].is_null() && result["requiresOpenaiAuth"] == true {
                    self.give_up(
                        FailKind::Login,
                        "Codex is not logged in. Run: codex login".into(),
                        out,
                    );
                } else if self.probe {
                    emit(
                        out,
                        Event::Ready {
                            session_id: String::new(),
                            model: None,
                            version: self.version.clone(),
                        },
                    );
                } else {
                    self.open_thread(out);
                }
            }
            Asked::Thread => {
                let id = text(&result["thread"], "id").to_owned();
                self.thread = Some(id.clone());
                let (model, version) = (owned(result, "model"), self.version.clone());
                emit(out, Event::Ready { session_id: id, model, version });
                self.next_turn(out);
            }
            Asked::Turn => self.running(text(&result["turn"], "id").to_owned(), out),
            Asked::Steer | Asked::Reason | Asked::Interrupt => {}
        }
    }

    fn running(&mut self, turn: String, out: &mut Out) {
        self.turn = Turn::Running(turn);
        if std::mem::take(&mut self.interrupt_soon) {
            self.interrupt(out);
        }
    }

    fn open_thread(&mut self, out: &mut Out) {
        let sandbox = match self.access {
            Access::ReadOnly => "read-only",
            Access::Edit => "workspace-write",
        };
        let mut params =
            json!({"cwd": self.cwd, "approvalPolicy": "on-request", "sandbox": sandbox});
        if let Some(m) = &self.model {
            params["model"] = json!(m);
        }
        let method = match &self.resume {
            Some(id) => {
                params["threadId"] = json!(id);
                params["excludeTurns"] = json!(true);
                "thread/resume"
            }
            None => "thread/start",
        };
        self.ask(Asked::Thread, method, params, String::new(), out);
    }

    fn on_request(&mut self, id: &Value, method: &str, params: &Value, out: &mut Out) {
        let (tool, mut detail) = match method {
            "item/commandExecution/requestApproval" => ("shell", params.clone()),
            "item/fileChange/requestApproval" => ("edit", params.clone()),
            "item/permissions/requestApproval" => ("permissions", params.clone()),
            // Answering at once keeps the agent from waiting for ever.
            "mcpServer/elicitation/request" => {
                out.push(Action::Write(json!({"id": id, "result": {"action": "decline"}})));
                return;
            }
            "item/tool/requestUserInput" => {
                emit(
                    out,
                    Event::Warning("Codex asked a question that sippy cannot show yet".into()),
                );
                out.push(Action::Write(json!({"id": id, "result": {"answers": {}}})));
                return;
            }
            _ => {
                emit(out, Event::Warning(format!("Codex sent an unknown request: {method}")));
                out.push(Action::Write(not_supported(id, method)));
                return;
            }
        };
        if let Some(changes) = self.changes.get(text(params, "itemId"))
            && detail.is_object()
        {
            detail["changes"] = changes.clone();
        }
        let mut summary = summarize(&detail);
        let paths: Vec<_> =
            detail["changes"].as_array().into_iter().flatten().map(|c| text(c, "path")).collect();
        if !paths.is_empty() {
            summary = sippy_core::one_line(&paths.join(" "), 160);
        } else if tool == "permissions" {
            summary = summarize(&params["permissions"]);
        } else if !params["networkApprovalContext"].is_null() {
            summary =
                format!("network access to {}", text(&params["networkApprovalContext"], "host"));
        }
        let key = id_text(id);
        self.approvals.insert(key.clone(), (id.clone(), method.to_owned(), params.clone()));
        emit(out, Event::Approval(ApprovalRequest { id: key, tool: tool.into(), summary, detail }));
    }

    fn answer(&mut self, id: &str, decision: &Decision, out: &mut Out) {
        let Some((id, method, params)) = self.approvals.remove(id) else { return };
        let allow = *decision == Decision::Allow;
        let result = if method == "item/permissions/requestApproval" {
            json!({"permissions": if allow { params["permissions"].clone() } else { json!({}) }, "scope": "turn"})
        } else {
            json!({"decision": if allow { "accept" } else { "decline" }})
        };
        out.push(Action::Write(json!({"id": id, "result": result})));
        // Codex's answer has no field for a reason, so it goes in as a message.
        if let Decision::Deny(why) = decision
            && !why.is_empty()
        {
            self.add(Asked::Reason, format!("I refused that: {why}"), out);
        }
    }

    fn steer(&mut self, prompt: String, out: &mut Out) {
        if matches!(self.turn, Turn::Running(_)) {
            self.add(Asked::Steer, prompt, out);
        } else {
            self.queue.push_back(prompt);
            self.next_turn(out);
        }
    }

    fn add(&mut self, what: Asked, prompt: String, out: &mut Out) {
        if let Turn::Running(turn) = &self.turn {
            let input = json!([{"type": "text", "text": prompt}]);
            let params = json!({"threadId": self.thread, "expectedTurnId": turn, "input": input});
            self.ask(what, "turn/steer", params, prompt, out);
        }
    }

    fn on_notice(&mut self, method: &str, p: &Value, out: &mut Out) {
        match method {
            "turn/started" if matches!(self.turn, Turn::Starting(_)) => {
                self.running(text(&p["turn"], "id").to_owned(), out)
            }
            "turn/completed" => {
                let turn = &p["turn"];
                // Ignore anything but the turn we wait for, e.g. a review Codex started itself.
                if let Turn::Running(id) = &self.turn
                    && id != text(turn, "id")
                {
                    return;
                }
                if self.turn == Turn::Idle {
                    return;
                }
                let outcome = match text(turn, "status") {
                    "completed" => Outcome::Completed,
                    "interrupted" => Outcome::Interrupted,
                    _ => {
                        let error = &turn["error"];
                        let info = error["codexErrorInfo"].to_string().to_lowercase();
                        let kind = if info.contains("usagelimit") || info.contains("ratelimit") {
                            FailKind::Quota
                        } else if info.contains("unauthorized") {
                            FailKind::Login
                        } else {
                            FailKind::Other
                        };
                        failed(
                            kind,
                            owned(error, "message")
                                .unwrap_or_else(|| "Codex reported a failure".into()),
                        )
                    }
                };
                self.end_turn(outcome, out);
            }
            "item/agentMessage/delta" => emit(out, Event::Delta(text(p, "delta").into())),
            "item/started" | "item/completed" => {
                self.on_item(method == "item/started", &p["item"], out)
            }
            "serverRequest/resolved" => {
                let id = id_text(&p["requestId"]);
                if self.approvals.remove(&id).is_some() {
                    emit(out, Event::ApprovalGone { id });
                }
            }
            "thread/tokenUsage/updated" => {
                let last = &p["tokenUsage"]["last"];
                let n = |k: &str| last[k].as_u64().unwrap_or(0);
                self.usage.input_tokens += n("inputTokens");
                self.usage.output_tokens += n("outputTokens");
                self.usage.cached_tokens += n("cachedInputTokens");
            }
            "account/rateLimits/updated" => {
                for window in ["primary", "secondary"] {
                    let w = &p["rateLimits"][window];
                    if let Some(used) = w["usedPercent"].as_f64() {
                        emit(
                            out,
                            Event::Quota {
                                window: window.into(),
                                used_percent: Some(used),
                                resets_at: w["resetsAt"].as_u64(),
                                blocked: used >= 100.0,
                            },
                        );
                    }
                }
            }
            "error" => {
                let message = text(&p["error"], "message");
                let retry = if p["willRetry"] == true { " (retrying)" } else { "" };
                emit(out, Event::Warning(format!("Codex: {message}{retry}")));
            }
            "warning" | "configWarning" => {
                let message =
                    owned(p, "message").or_else(|| owned(p, "summary")).unwrap_or_default();
                emit(out, Event::Warning(format!("Codex: {message}")));
            }
            _ => {}
        }
    }

    fn on_item(&mut self, started: bool, item: &Value, out: &mut Out) {
        let id = text(item, "id").to_owned();
        let (name, summary) = match text(item, "type") {
            "agentMessage" => {
                if !started && !text(item, "text").is_empty() {
                    emit(out, Event::Message(text(item, "text").into()));
                }
                return;
            }
            "commandExecution" => ("shell".to_owned(), summarize(item)),
            "fileChange" => {
                let paths: Vec<_> = item["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| text(c, "path"))
                    .collect();
                let summary = sippy_core::one_line(&paths.join(" "), 160);
                if started {
                    self.changes.insert(id.clone(), item["changes"].clone());
                }
                ("edit".into(), summary)
            }
            "mcpToolCall" => (
                format!("{}.{}", text(item, "server"), text(item, "tool")),
                summarize(&item["arguments"]),
            ),
            "webSearch" => ("search".into(), summarize(item)),
            _ => return,
        };
        if started {
            emit(out, Event::ToolStart { id, name, summary });
        } else {
            emit(
                out,
                Event::ToolEnd {
                    id,
                    ok: text(item, "status") != "failed" && text(item, "status") != "declined",
                },
            );
        }
    }
}

impl Driver for Codex {
    fn start(&mut self, out: &mut Out) {
        let info = json!({"name": "sippy", "title": "sippy", "version": env!("CARGO_PKG_VERSION")});
        self.ask(Asked::Initialize, "initialize", json!({"clientInfo": info}), String::new(), out);
    }

    fn on_message(&mut self, msg: Value, out: &mut Out) {
        match (msg.get("id"), msg.get("method").and_then(Value::as_str)) {
            (Some(id), Some(method)) => self.on_request(id, method, &msg["params"], out),
            (None, Some(method)) => self.on_notice(method, &msg["params"], out),
            (Some(id), None) => {
                if let Some(id) = id.as_u64()
                    && let Some((what, note)) = self.asked.remove(&id)
                {
                    self.on_reply(id, what, note, &msg, out);
                }
            }
            (None, None) => {}
        }
    }

    fn on_command(&mut self, cmd: Command, out: &mut Out) {
        match cmd {
            Command::Send(prompt) => {
                self.queue.push_back(prompt);
                self.next_turn(out);
            }
            Command::Steer(prompt) => self.steer(prompt, out),
            Command::Interrupt => self.interrupt(out),
            Command::Answer { id, decision } => self.answer(&id, &decision, out),
            Command::ToolResult { .. } | Command::Stop => {}
        }
    }

    fn on_exit(&mut self, out: &mut Out) {
        let open = usize::from(self.turn != Turn::Idle) + self.queue.len();
        for _ in 0..open {
            done(out, died(self.interrupt_soon), Usage::default(), false);
        }
        self.queue.clear();
        self.turn = Turn::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex() -> Codex {
        Codex::new("/w".into(), Access::Edit, None, None, false)
    }

    fn feed(d: &mut Codex, msgs: &[Value]) -> Out {
        let mut out = Out::new();
        for m in msgs {
            d.on_message(m.clone(), &mut out);
        }
        out
    }

    fn cmd(d: &mut Codex, c: Command) -> Out {
        let mut out = Out::new();
        d.on_command(c, &mut out);
        out
    }

    fn opened() -> Codex {
        let mut d = codex();
        d.start(&mut Out::new());
        feed(
            &mut d,
            &[
                json!({"id":1,"result":{"userAgent":"sippy/0.179.0 (x)"}}),
                json!({"id":2,"result":{"account":{"type":"chatgpt"},"requiresOpenaiAuth":true}}),
                json!({"id":3,"result":{"thread":{"id":"thr"},"model":"m"}}),
            ],
        );
        d
    }

    fn method(a: &Action) -> &str {
        match a {
            Action::Write(v) => text(v, "method"),
            _ => "",
        }
    }

    #[test]
    fn missing_login_fails_prompts_instead_of_starting_a_thread() {
        let mut d = codex();
        d.start(&mut Out::new());
        cmd(&mut d, Command::Send("a".into()));
        let out = feed(
            &mut d,
            &[
                json!({"id":1,"result":{}}),
                json!({"id":2,"result":{"account":null,"requiresOpenaiAuth":true}}),
            ],
        );
        assert!(!out.iter().any(|a| method(a) == "thread/start"));
        assert_eq!(out.last(), Some(&Action::Close));
        let login = |o: &Out| {
            o.iter().any(|a| {
                matches!(
                    a,
                    Action::Emit(Event::TurnDone {
                        outcome: Outcome::Failed { kind: FailKind::Login, .. },
                        ..
                    })
                )
            })
        };
        assert!(login(&out));
        assert!(login(&cmd(&mut d, Command::Send("b".into()))));
    }

    #[test]
    fn second_prompt_waits_and_early_interrupt_is_kept() {
        let mut d = opened();
        assert_eq!(method(&cmd(&mut d, Command::Send("a".into()))[0]), "turn/start");
        assert!(cmd(&mut d, Command::Send("b".into())).is_empty());
        assert!(cmd(&mut d, Command::Interrupt).is_empty());
        let out = feed(&mut d, &[json!({"id":4,"result":{"turn":{"id":"t1"}}})]);
        assert_eq!(method(&out[0]), "turn/interrupt");
        let out = feed(
            &mut d,
            &[
                json!({"method":"turn/completed","params":{"turn":{"id":"t1","status":"interrupted"}}}),
            ],
        );
        assert!(matches!(
            out[0],
            Action::Emit(Event::TurnDone { outcome: Outcome::Interrupted, .. })
        ));
        assert_eq!(method(&out[1]), "turn/start");
    }

    #[test]
    fn late_steer_becomes_the_next_prompt() {
        let mut d = opened();
        cmd(&mut d, Command::Send("a".into()));
        feed(&mut d, &[json!({"id":4,"result":{"turn":{"id":"t1"}}})]);
        assert_eq!(method(&cmd(&mut d, Command::Steer("more".into()))[0]), "turn/steer");
        let out = feed(
            &mut d,
            &[
                json!({"method":"turn/completed","params":{"turn":{"id":"t1","status":"completed"}}}),
                json!({"id":5,"error":{"message":"no active turn"}}),
            ],
        );
        assert_eq!(method(out.last().unwrap()), "turn/start");
    }

    #[test]
    fn a_late_reply_does_not_touch_the_next_turn() {
        let mut d = opened();
        cmd(&mut d, Command::Send("a".into()));
        cmd(&mut d, Command::Send("b".into()));
        let turn = |m: &str, id: &str| json!({"method":m,"params":{"turn":{"id":id,"status":"completed"}}});
        feed(&mut d, &[turn("turn/started", "t1"), turn("turn/completed", "t1")]);
        // The reply to "a" arrives while "b" is starting.
        assert!(feed(&mut d, &[json!({"id":4,"error":{"message":"late"}})]).is_empty());
        let out = feed(
            &mut d,
            &[json!({"id":5,"result":{"turn":{"id":"t2"}}}), turn("turn/completed", "t2")],
        );
        assert!(matches!(
            &out[..],
            [Action::Emit(Event::TurnDone { outcome: Outcome::Completed, .. })]
        ));
    }

    #[test]
    fn unknown_requests_get_an_answer() {
        let mut d = opened();
        let out = feed(&mut d, &[json!({"id":"s1","method":"new/thing","params":{}})]);
        assert!(
            matches!(out.last(), Some(Action::Write(v)) if v["id"] == "s1" && v["error"]["code"] == -32601)
        );
    }

    #[test]
    fn file_approval_names_the_files() {
        let mut d = opened();
        cmd(&mut d, Command::Send("a".into()));
        let out = feed(
            &mut d,
            &[
                json!({"method":"turn/started","params":{"turn":{"id":"t1"}}}),
                json!({"method":"item/started","params":{"item":{"type":"fileChange","id":"i","changes":[{"path":"a.rs"}],"status":"inProgress"}}}),
                json!({"id":7,"method":"item/fileChange/requestApproval","params":{"itemId":"i"}}),
            ],
        );
        let Some(Action::Emit(Event::Approval(a))) = out.last() else { panic!("{out:?}") };
        assert_eq!((a.summary.as_str(), a.id.as_str()), ("a.rs", "7"));
        let out =
            cmd(&mut d, Command::Answer { id: "7".into(), decision: Decision::Deny("no".into()) });
        assert_eq!(out[0], Action::Write(json!({"id":7,"result":{"decision":"decline"}})));
        assert_eq!(method(&out[1]), "turn/steer");
    }
}
