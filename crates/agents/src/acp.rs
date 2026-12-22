//! Antigravity: `agy acp`, the Agent Client Protocol (JSON-RPC 2.0 over stdio).
//! `agy -p` is not used: it refuses what needs approval instead of asking.

use crate::driver::*;
use serde_json::{Value, json};
use sippy_core::{
    Access, ApprovalRequest, Command, Decision, Event, FailKind, Outcome, Usage, one_line,
    summarize,
};
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, PartialEq)]
enum Asked {
    Initialize,
    Session,
    Setting,
    Prompt,
}

pub struct Acp {
    cwd: String,
    access: Access,
    model: Option<String>,
    resume: Option<String>,
    probe: bool,
    next_id: u64,
    asked: HashMap<u64, Asked>,
    session: Option<String>,
    broken: Option<Outcome>,
    busy: bool,
    interrupting: bool,
    queue: VecDeque<String>,
    approvals: HashMap<String, (Value, Value)>,
    /// Text of the current message; ACP sends only pieces.
    message: String,
    version: Option<String>,
}

impl Acp {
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
            session: None,
            broken: None,
            busy: false,
            interrupting: false,
            queue: VecDeque::new(),
            approvals: HashMap::new(),
            message: String::new(),
            version: None,
        }
    }

    fn ask(&mut self, what: Asked, method: &str, params: Value, out: &mut Out) {
        self.next_id += 1;
        self.asked.insert(self.next_id, what);
        out.push(Action::Write(
            json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}),
        ));
    }

    fn next_turn(&mut self, out: &mut Out) {
        if let Some(outcome) = &self.broken {
            for _ in self.queue.drain(..) {
                done(out, outcome.clone(), Usage::default(), false);
            }
            return;
        }
        let (Some(session), false) = (self.session.clone(), self.busy) else { return };
        let Some(prompt) = self.queue.pop_front() else { return };
        self.busy = true;
        let params = json!({"sessionId": session, "prompt": [{"type": "text", "text": prompt}]});
        self.ask(Asked::Prompt, "session/prompt", params, out);
    }

    fn flush(&mut self, out: &mut Out) {
        if !self.message.is_empty() {
            emit(out, Event::Message(std::mem::take(&mut self.message)));
        }
    }

    fn end_turn(&mut self, outcome: Outcome, usage: Usage, out: &mut Out) {
        self.flush(out);
        self.busy = false;
        self.interrupting = false;
        for (id, _) in self.approvals.drain() {
            emit(out, Event::ApprovalGone { id });
        }
        let more = !self.queue.is_empty();
        done(out, outcome, usage, more);
        self.next_turn(out);
    }

    fn on_reply(&mut self, what: Asked, msg: &Value, out: &mut Out) {
        if let Some(error) = msg.get("error") {
            let message = format!(
                "Antigravity: {}",
                owned(error, "message").unwrap_or_else(|| error.to_string())
            );
            // -32000 is ACP's "authentication required".
            let kind = if error["code"] == -32000 { FailKind::Login } else { FailKind::Other };
            match what {
                Asked::Prompt if self.interrupting => {
                    self.end_turn(Outcome::Interrupted, Usage::default(), out)
                }
                Asked::Prompt => self.end_turn(failed(kind, message), Usage::default(), out),
                Asked::Setting => emit(out, Event::Warning(message)),
                Asked::Initialize | Asked::Session => {
                    emit(out, Event::Warning(message.clone()));
                    self.broken = Some(failed(kind, message));
                    self.next_turn(out);
                    out.push(Action::Close);
                }
            }
            return;
        }
        let result = &msg["result"];
        match what {
            Asked::Initialize => {
                self.version = owned(&result["agentInfo"], "version");
                if self.probe {
                    emit(
                        out,
                        Event::Ready {
                            session_id: String::new(),
                            model: None,
                            version: self.version.clone(),
                        },
                    );
                    return;
                }
                let caps = &result["agentCapabilities"];
                let mut params = json!({"cwd": self.cwd, "mcpServers": []});
                let method = match &self.resume {
                    None => "session/new",
                    Some(id) => {
                        params["sessionId"] = json!(id);
                        // `load` replays the whole conversation first; `resume` does not.
                        if caps["sessionCapabilities"]["resume"].is_object() {
                            "session/resume"
                        } else {
                            "session/load"
                        }
                    }
                };
                self.ask(Asked::Session, method, params, out);
            }
            Asked::Session => {
                let Some(id) = owned(result, "sessionId").or_else(|| self.resume.clone()) else {
                    self.broken = Some(failed(FailKind::Other, "Antigravity opened no session"));
                    self.next_turn(out);
                    out.push(Action::Close);
                    return;
                };
                self.message.clear();
                self.session = Some(id.clone());
                let offered = |list: &Value, key: &str, want: &str| {
                    list.as_array().is_some_and(|a| a.iter().any(|m| m[key] == want))
                };
                let mut current = owned(&result["models"], "currentModelId");
                if let Some(want) = self.model.clone() {
                    if offered(&result["models"]["availableModels"], "modelId", &want) {
                        self.ask(
                            Asked::Setting,
                            "session/set_model",
                            json!({"sessionId": id, "modelId": want}),
                            out,
                        );
                        current = Some(want);
                    } else {
                        emit(
                            out,
                            Event::Warning(format!(
                                "Antigravity has no model '{want}'; using its default"
                            )),
                        );
                    }
                }
                // Set the mode always: the user's own default may be a looser one.
                let mode = if self.access == Access::Edit { "accept-edits" } else { "default" };
                if offered(&result["modes"]["availableModes"], "id", mode) {
                    self.ask(
                        Asked::Setting,
                        "session/set_mode",
                        json!({"sessionId": id, "modeId": mode}),
                        out,
                    );
                }
                emit(
                    out,
                    Event::Ready { session_id: id, model: current, version: self.version.clone() },
                );
                self.next_turn(out);
            }
            Asked::Setting => {}
            Asked::Prompt => {
                let outcome = match text(result, "stopReason") {
                    "end_turn" => Outcome::Completed,
                    "cancelled" => Outcome::Interrupted,
                    other => failed(FailKind::Other, format!("Antigravity stopped: {other}")),
                };
                let n = |k: &str| result["usage"][k].as_u64().unwrap_or(0);
                let usage = Usage {
                    input_tokens: n("inputTokens"),
                    output_tokens: n("outputTokens"),
                    cached_tokens: n("cachedReadTokens"),
                };
                self.end_turn(outcome, usage, out);
            }
        }
    }

    fn on_request(&mut self, id: &Value, method: &str, params: &Value, out: &mut Out) {
        if method != "session/request_permission" {
            emit(out, Event::Warning(format!("Antigravity sent an unknown request: {method}")));
            out.push(Action::Write(not_supported(id, method)));
            return;
        }
        if self.interrupting {
            out.push(Action::Write(cancelled(id)));
            return;
        }
        let call = &params["toolCall"];
        let mut summary = summarize(&call["rawInput"]);
        if summary.is_empty() {
            summary = one_line(text(call, "title"), 160);
        }
        let tool =
            owned(call, "kind").or_else(|| owned(call, "title")).unwrap_or_else(|| "tool".into());
        let key = id_text(id);
        self.approvals.insert(key.clone(), (id.clone(), params["options"].clone()));
        emit(
            out,
            Event::Approval(ApprovalRequest {
                id: key,
                tool: one_line(&tool, 40),
                summary,
                detail: call.clone(),
            }),
        );
    }

    fn answer(&mut self, id: &str, decision: &Decision, out: &mut Out) {
        let Some((id, options)) = self.approvals.remove(id) else { return };
        // Only the "once" options: "always" would be stored in the agent's own settings.
        let want = if *decision == Decision::Allow { "allow_once" } else { "reject_once" };
        let option = options.as_array().into_iter().flatten().find(|o| o["kind"] == want);
        match option {
            Some(o) => {
                let outcome = json!({"outcome": "selected", "optionId": o["optionId"]});
                out.push(Action::Write(
                    json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}),
                ));
            }
            None => {
                if *decision == Decision::Allow {
                    emit(
                        out,
                        Event::Warning(
                            "Antigravity offered no way to allow this once; refused".into(),
                        ),
                    );
                }
                out.push(Action::Write(cancelled(&id)));
            }
        }
        if let Decision::Deny(why) = decision
            && !why.is_empty()
        {
            // A new prompt would be a turn nobody asked for.
            emit(
                out,
                Event::Warning(
                    "Antigravity cannot be told the reason; send it as a message if needed".into(),
                ),
            );
        }
    }

    fn on_update(&mut self, u: &Value, out: &mut Out) {
        // Before the session is open these are replays of old messages.
        if self.session.is_none() {
            return;
        }
        match text(u, "sessionUpdate") {
            "agent_message_chunk" => {
                let piece = text(&u["content"], "text");
                self.message.push_str(piece);
                emit(out, Event::Delta(piece.into()));
            }
            "tool_call" => {
                self.flush(out);
                let mut summary = summarize(&u["rawInput"]);
                if summary.is_empty() {
                    summary = one_line(text(u, "title"), 160);
                }
                let name = owned(u, "kind").unwrap_or_else(|| "tool".into());
                emit(out, Event::ToolStart { id: text(u, "toolCallId").into(), name, summary });
                self.tool_end(u, out);
            }
            "tool_call_update" => self.tool_end(u, out),
            _ => {}
        }
    }

    fn tool_end(&self, u: &Value, out: &mut Out) {
        let status = text(u, "status");
        if status == "completed" || status == "failed" {
            emit(
                out,
                Event::ToolEnd { id: text(u, "toolCallId").into(), ok: status == "completed" },
            );
        }
    }
}

fn cancelled(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": {"outcome": "cancelled"}}})
}

impl Driver for Acp {
    fn start(&mut self, out: &mut Out) {
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            "clientInfo": {"name": "sippy", "title": "sippy", "version": env!("CARGO_PKG_VERSION")},
        });
        self.ask(Asked::Initialize, "initialize", params, out);
    }

    fn on_message(&mut self, msg: Value, out: &mut Out) {
        match (msg.get("id"), msg.get("method").and_then(Value::as_str)) {
            (Some(id), Some(method)) => self.on_request(id, method, &msg["params"], out),
            (None, Some("session/update")) => self.on_update(&msg["params"]["update"], out),
            (Some(id), None) => {
                if let Some(what) = id.as_u64().and_then(|id| self.asked.remove(&id)) {
                    self.on_reply(what, &msg, out);
                }
            }
            _ => {}
        }
    }

    fn on_command(&mut self, cmd: Command, out: &mut Out) {
        match cmd {
            // ACP has no way to add to a running turn, so a steer is the very next prompt.
            Command::Steer(prompt) => {
                self.queue.push_front(prompt);
                self.next_turn(out);
            }
            Command::Send(prompt) => {
                self.queue.push_back(prompt);
                self.next_turn(out);
            }
            Command::Interrupt if self.busy && !self.interrupting => {
                self.interrupting = true;
                out.push(Action::Write(
                    json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.session}}),
                ));
                // The protocol requires an answer to every open question.
                for (key, (id, _)) in self.approvals.drain() {
                    out.push(Action::Write(cancelled(&id)));
                    emit(out, Event::ApprovalGone { id: key });
                }
            }
            Command::Answer { id, decision } => self.answer(&id, &decision, out),
            Command::Interrupt | Command::ToolResult { .. } | Command::Stop => {}
        }
    }

    fn on_exit(&mut self, out: &mut Out) {
        self.flush(out);
        for _ in 0..usize::from(self.busy) + self.queue.len() {
            done(out, died(self.interrupting), Usage::default(), false);
        }
        self.busy = false;
        self.queue.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(d: &mut Acp, msgs: &[Value]) -> Out {
        let mut out = Out::new();
        for m in msgs {
            d.on_message(m.clone(), &mut out);
        }
        out
    }

    fn cmd(d: &mut Acp, c: Command) -> Out {
        let mut out = Out::new();
        d.on_command(c, &mut out);
        out
    }

    fn acp(resume: Option<&str>) -> Acp {
        let mut d = Acp::new("/w".into(), Access::Edit, None, resume.map(Into::into), false);
        d.start(&mut Out::new());
        d
    }

    fn ask_permission(kinds: &[&str]) -> Value {
        let options: Vec<_> =
            kinds.iter().map(|k| json!({"optionId": format!("o-{k}"), "kind": k})).collect();
        json!({"id":0,"method":"session/request_permission","params":{"toolCall":{"title":"Run ls","rawInput":{}},"options":options}})
    }

    fn busy() -> Acp {
        let mut d = acp(None);
        feed(&mut d, &[json!({"id":1,"result":{}}), json!({"id":2,"result":{"sessionId":"s"}})]);
        cmd(&mut d, Command::Send("go".into()));
        d
    }

    #[test]
    fn load_hides_the_replay() {
        let mut d = acp(Some("old"));
        let out =
            feed(&mut d, &[json!({"id":1,"result":{"agentCapabilities":{"loadSession":true}}})]);
        assert!(matches!(&out[0], Action::Write(v) if v["method"] == "session/load"));
        let chunk = json!({"method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"old"}}}});
        assert!(feed(&mut d, &[chunk]).is_empty());
        let out = feed(&mut d, &[json!({"id":2,"result":{}})]);
        assert!(
            matches!(&out[..], [Action::Emit(Event::Ready { session_id, .. })] if session_id == "old")
        );
    }

    #[test]
    fn never_picks_an_always_option() {
        let mut d = busy();
        feed(&mut d, &[ask_permission(&["allow_always", "allow_once", "reject_once"])]);
        let out = cmd(&mut d, Command::Answer { id: "0".into(), decision: Decision::Allow });
        assert!(
            matches!(&out[..], [Action::Write(v)] if v["result"]["outcome"]["optionId"] == "o-allow_once")
        );
        feed(&mut d, &[ask_permission(&["allow_always"])]);
        let out = cmd(&mut d, Command::Answer { id: "0".into(), decision: Decision::Allow });
        assert!(
            matches!(out.last(), Some(Action::Write(v)) if v["result"]["outcome"]["outcome"] == "cancelled")
        );
    }

    #[test]
    fn interrupt_answers_open_questions() {
        let mut d = busy();
        feed(&mut d, &[ask_permission(&["allow_once"])]);
        let out = cmd(&mut d, Command::Interrupt);
        assert!(matches!(&out[0], Action::Write(v) if v["method"] == "session/cancel"));
        assert!(
            matches!(&out[1], Action::Write(v) if v["result"]["outcome"]["outcome"] == "cancelled")
        );
        assert_eq!(out[2], Action::Emit(Event::ApprovalGone { id: "0".into() }));
        let out = feed(&mut d, &[json!({"id":3,"result":{"stopReason":"cancelled"}})]);
        assert!(matches!(
            &out[..],
            [Action::Emit(Event::TurnDone { outcome: Outcome::Interrupted, .. })]
        ));
    }
}
