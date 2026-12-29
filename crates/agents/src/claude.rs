//! Claude Code: `claude -p` with newline-delimited JSON in both directions.
//! Permission questions do not arrive here but through [`crate::bridge`].

use crate::driver::*;
use serde_json::{Value, json};
use sippy_core::{Command, Event, FailKind, Outcome, Usage, summarize};
use std::collections::VecDeque;
use uuid::Uuid;

#[derive(Default)]
pub struct Claude {
    /// Messages of the running turn: its prompt, then what was added to it.
    open: Vec<String>,
    /// Prompts for later turns. They wait here because Claude would read them during
    /// the running turn and answer several with one result.
    queue: VecDeque<String>,
    interrupting: bool,
    /// This Claude version names the message it answers.
    names: bool,
    /// The running turn answers one of our messages.
    ours: bool,
    /// The error named by the last assistant message, e.g. `rate_limit`.
    error: Option<String>,
    ready: bool,
}

impl Claude {
    fn send(&mut self, content: String, out: &mut Out) {
        let uuid = Uuid::new_v4().to_string();
        // Without a `priority`, Claude reads a message during a turn as soon as its
        // running tool calls finish.
        out.push(Action::Write(json!({
            "type": "user",
            "uuid": uuid,
            "message": {"role": "user", "content": content},
            "parent_tool_use_id": null,
        })));
        self.open.push(uuid);
    }

    fn next_turn(&mut self, out: &mut Out) {
        if self.open.is_empty()
            && let Some(prompt) = self.queue.pop_front()
        {
            self.send(prompt, out);
        }
    }

    fn assistant(&mut self, msg: &Value, out: &mut Out) {
        if let Some(e) = owned(msg, "error") {
            self.error = Some(e);
        }
        quota_report(&msg["usage_report"]["rate_limits"]["limits"], out);
        let mut full = String::new();
        for block in msg["message"]["content"].as_array().into_iter().flatten() {
            match text(block, "type") {
                "text" => full.push_str(text(block, "text")),
                "tool_use" => emit(
                    out,
                    Event::ToolStart {
                        id: text(block, "id").into(),
                        name: text(block, "name").into(),
                        summary: summarize(&block["input"]),
                    },
                ),
                _ => {}
            }
        }
        if !full.is_empty() {
            emit(out, Event::Message(full));
        }
    }

    fn result(&mut self, msg: &Value, out: &mut Out) {
        let names = named(msg);
        let mine = |u: &String| names.iter().any(|n| n == u);
        let ours = std::mem::take(&mut self.ours)
            || !self.names
            || self.interrupting
            || msg["is_error"] == true;
        // Claude can start turns itself, for example when a background command ends.
        // Their results name no message of ours, or none at all.
        if self.open.is_empty() || !ours || !names.is_empty() && !self.open.iter().any(mine) {
            return;
        }
        // An addition that came too late stays open: Claude answers it in its own turn.
        self.open.retain(|u| !names.is_empty() && !mine(u));
        let error = self.error.take();
        let reason = text(msg, "terminal_reason");
        let outcome = if std::mem::take(&mut self.interrupting) || reason.starts_with("aborted") {
            Outcome::Interrupted
        } else if msg["is_error"] == true || text(msg, "subtype") != "success" {
            // `subtype` stays "success" when an API error ends the turn: check `is_error`.
            let status = msg["api_error_status"].as_u64();
            let kind = match (error.as_deref(), status) {
                (Some("rate_limit" | "billing_error"), _) | (_, Some(429)) => FailKind::Quota,
                (Some("authentication_failed" | "oauth_org_not_allowed"), _) | (_, Some(401)) => {
                    FailKind::Login
                }
                // Without internet it is `server_error`, too, and without a status.
                (Some("server_error" | "overloaded"), _) | (_, Some(500..)) => {
                    FailKind::Unreachable
                }
                _ => FailKind::Other,
            };
            let message = owned(msg, "result")
                .or_else(|| {
                    msg["errors"]
                        .as_array()
                        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; "))
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| text(msg, "subtype").to_owned());
            failed(kind, message)
        } else {
            Outcome::Completed
        };
        let u = &msg["usage"];
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let cached = n("cache_read_input_tokens");
        let usage = Usage {
            input_tokens: n("input_tokens") + n("cache_creation_input_tokens") + cached,
            output_tokens: n("output_tokens"),
            cached_tokens: cached,
        };
        let more = !self.open.is_empty() || !self.queue.is_empty();
        done(out, outcome, usage, more);
        self.next_turn(out);
    }
}

/// The ids of the messages this one answers.
fn named(msg: &Value) -> Vec<&str> {
    let many = msg["user_message_uuids"].as_array().into_iter().flatten();
    many.chain([&msg["user_message_uuid"]]).filter_map(Value::as_str).collect()
}

fn quota_report(limits: &Value, out: &mut Out) {
    for row in limits.as_array().into_iter().flatten() {
        let Some(percent) = row["percent"].as_f64() else { continue };
        emit(
            out,
            Event::Quota {
                window: text(row, "kind").into(),
                used_percent: Some(percent),
                resets_at: row["resets_at"].as_u64(),
                blocked: percent >= 100.0,
            },
        );
    }
}

impl Driver for Claude {
    fn start(&mut self, _: &mut Out) {}

    fn on_message(&mut self, msg: Value, out: &mut Out) {
        // Messages of Claude's own subagents: only the main conversation is shown.
        if !msg["parent_tool_use_id"].is_null() {
            return;
        }
        let names = named(&msg);
        self.names |= !names.is_empty();
        self.ours |= names.iter().any(|n| self.open.iter().any(|u| u == n));
        match text(&msg, "type") {
            "stream_event" => {
                let delta = &msg["event"]["delta"];
                if text(delta, "type") == "text_delta" {
                    emit(out, Event::Delta(text(delta, "text").into()));
                }
            }
            "assistant" => self.assistant(&msg, out),
            "user" => {
                for block in msg["message"]["content"].as_array().into_iter().flatten() {
                    if text(block, "type") == "tool_result" {
                        let ok = block["is_error"] != true;
                        emit(out, Event::ToolEnd { id: text(block, "tool_use_id").into(), ok });
                    }
                }
            }
            "result" => self.result(&msg, out),
            "system" => match text(&msg, "subtype") {
                // Claude repeats `init` at the start of every turn.
                "init" if !self.ready => {
                    self.ready = true;
                    emit(
                        out,
                        Event::Ready {
                            session_id: text(&msg, "session_id").into(),
                            model: owned(&msg, "model"),
                            version: owned(&msg, "claude_code_version"),
                        },
                    );
                }
                "api_retry" => {
                    let why = owned(&msg, "error").unwrap_or_else(|| "unknown error".into());
                    emit(out, Event::Warning(format!("Claude is retrying: {why}")));
                }
                "informational" if text(&msg, "level") == "warning" => {
                    emit(out, Event::Warning(text(&msg, "content").into()));
                }
                _ => {}
            },
            "rate_limit_event" => {
                let info = &msg["rate_limit_info"];
                if let Some(all) = info["unifiedWindows"].as_object().filter(|a| !a.is_empty()) {
                    for (name, w) in all {
                        // Not documented, but seen live: 0.9 is 90 %.
                        let used = w["utilization"].as_f64().filter(|u| (0.0..=1.5).contains(u));
                        emit(
                            out,
                            Event::Quota {
                                window: name.clone(),
                                used_percent: used.map(|u| (u * 100.0).round()),
                                resets_at: w["resetsAt"].as_u64(),
                                blocked: text(w, "status") == "rejected",
                            },
                        );
                    }
                    return;
                }
                emit(
                    out,
                    Event::Quota {
                        window: owned(info, "rateLimitType").unwrap_or_else(|| "plan".into()),
                        used_percent: None,
                        resets_at: info["resetsAt"].as_u64(),
                        blocked: text(info, "status") == "rejected",
                    },
                );
            }
            _ => {}
        }
    }

    fn on_command(&mut self, cmd: Command, out: &mut Out) {
        match cmd {
            Command::Send(t) => {
                self.queue.push_back(t);
                self.next_turn(out);
            }
            Command::Steer(t) => self.send(t, out),
            Command::Interrupt if !self.open.is_empty() => {
                // SIGINT also stops the turn, but then Claude ends and takes the next prompt with
                // it. So that is only for a second try.
                if std::mem::replace(&mut self.interrupting, true) {
                    out.push(Action::Signal);
                    return;
                }
                out.push(Action::Write(json!({
                    "type": "control_request",
                    "request_id": Uuid::new_v4().to_string(),
                    "request": {"subtype": "interrupt"},
                })));
            }
            Command::Interrupt
            | Command::Answer { .. }
            | Command::ToolResult { .. }
            | Command::Stop => {}
        }
    }

    fn on_exit(&mut self, out: &mut Out) {
        for _ in 0..usize::from(!self.open.is_empty()) + self.queue.len() {
            done(out, died(self.interrupting), Usage::default(), false);
        }
        self.open.clear();
        self.queue.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(d: &mut Claude, msg: Value) -> Out {
        let mut out = Out::new();
        d.on_message(msg, &mut out);
        out
    }

    fn sent(d: &mut Claude, t: &str) -> String {
        let mut out = Out::new();
        d.on_command(Command::Send(t.into()), &mut out);
        let Action::Write(v) = &out[0] else { panic!("{out:?}") };
        text(v, "uuid").to_owned()
    }

    fn outcome(out: &Out) -> &Outcome {
        match out.as_slice() {
            [Action::Emit(Event::TurnDone { outcome, .. })] => outcome,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn api_error_with_subtype_success_is_a_failure() {
        let mut d = Claude::default();
        sent(&mut d, "x");
        run(&mut d, json!({"type":"assistant","error":"rate_limit","message":{"content":[]}}));
        let out = run(
            &mut d,
            json!({"type":"result","subtype":"success","is_error":true,"result":"limit"}),
        );
        assert_eq!(outcome(&out), &failed(FailKind::Quota, "limit"));
    }

    #[test]
    fn no_internet_is_not_the_fault_of_the_task() {
        let mut d = Claude::default();
        sent(&mut d, "x");
        // What Claude Code 2.1.358 says with the network cut off.
        run(&mut d, json!({"type":"assistant","error":"server_error","message":{"content":[]}}));
        let text = "API Error: Can't reach the API server";
        let out = run(
            &mut d,
            json!({"type":"result","subtype":"success","is_error":true,"api_error_status":null,"result":text}),
        );
        assert_eq!(outcome(&out), &failed(FailKind::Unreachable, text));
    }

    #[test]
    fn one_result_per_prompt() {
        let mut d = Claude::default();
        let a = sent(&mut d, "a");
        let mut out = Out::new();
        d.on_command(Command::Send("b".into()), &mut out);
        assert!(out.is_empty(), "b must wait");
        // A turn that Claude started itself.
        assert!(
            run(&mut d, json!({"type":"result","subtype":"success","user_message_uuid":"other"}))
                .is_empty()
        );
        let out = run(&mut d, json!({"type":"result","subtype":"success","user_message_uuid":a}));
        assert!(
            matches!(&out[..], [Action::Emit(Event::TurnDone { .. }), Action::Write(b)] if b["message"]["content"] == "b")
        );
        // Claude's own turn again, this time without a name.
        assert!(run(&mut d, json!({"type":"result","subtype":"success"})).is_empty());
        // Failures always end the turn: better one too many than waiting for ever.
        let out = run(&mut d, json!({"type":"result","subtype":"success","is_error":true}));
        assert!(matches!(outcome(&out), Outcome::Failed { .. }));
    }

    #[test]
    fn older_versions_name_nothing() {
        let mut d = Claude::default();
        sent(&mut d, "a");
        assert_eq!(
            outcome(&run(&mut d, json!({"type":"result","subtype":"success"}))),
            &Outcome::Completed
        );
        assert!(run(&mut d, json!({"type":"result","subtype":"success"})).is_empty());
    }

    #[test]
    fn a_late_addition_gets_its_own_turn() {
        let mut d = Claude::default();
        let a = sent(&mut d, "a");
        d.on_command(Command::Steer("more".into()), &mut Out::new());
        run(&mut d, json!({"type":"result","subtype":"success","user_message_uuid":a}));
        let mut out = Out::new();
        d.on_exit(&mut out);
        assert!(matches!(outcome(&out), Outcome::Failed { kind: FailKind::Died, .. }));
    }

    #[test]
    fn reads_how_much_of_the_plan_is_used() {
        let w = json!({"five_hour": {"utilization": 0.9, "resetsAt": 7, "status": "allowed"},
            "seven_day": {"utilization": 64, "status": "rejected"}});
        let info = json!({"status": "allowed", "rateLimitType": "five_hour", "unifiedWindows": w});
        let out = run(
            &mut Claude::default(),
            json!({"type": "rate_limit_event", "rate_limit_info": info}),
        );
        let quota = |window: &str, used_percent, resets_at, blocked| {
            Action::Emit(Event::Quota { window: window.into(), used_percent, resets_at, blocked })
        };
        // An unknown unit is not guessed.
        assert_eq!(
            out,
            [quota("five_hour", Some(90.0), Some(7), false), quota("seven_day", None, None, true)]
        );
    }

    #[test]
    fn interrupt_needs_a_running_turn() {
        let mut d = Claude::default();
        let mut out = Out::new();
        d.on_command(Command::Interrupt, &mut out);
        assert!(out.is_empty());
        sent(&mut d, "x");
        d.on_command(Command::Interrupt, &mut out);
        d.on_command(Command::Interrupt, &mut out);
        let [Action::Write(ask), Action::Signal] = &out[..] else { panic!("{out:?}") };
        assert_eq!(ask["request"]["subtype"], "interrupt");
        let out = run(
            &mut d,
            json!({"type":"result","subtype":"error_during_execution","is_error":true}),
        );
        assert_eq!(outcome(&out), &Outcome::Interrupted);
    }

    #[test]
    fn subagent_messages_are_hidden_and_usage_is_read() {
        let mut d = Claude::default();
        let msg = json!({"type":"assistant","parent_tool_use_id":"t","message":{"content":[{"type":"text","text":"x"}]}});
        assert!(run(&mut d, msg).is_empty());
        let out = run(
            &mut d,
            json!({"type":"assistant","message":{"content":[]},"usage_report":{"rate_limits":{"limits":[{"kind":"session","percent":41}]}}}),
        );
        assert!(
            matches!(&out[..], [Action::Emit(Event::Quota { used_percent: Some(p), blocked: false, .. })] if *p == 41.0)
        );
    }
}
