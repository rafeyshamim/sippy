//! Feeds the drivers random messages and commands. Whatever an agent sends, a driver
//! must not panic, and every prompt must end exactly once.

use crate::{driver::*, driver_for, session::Spec};
use serde_json::{Map, Value, json};
use sippy_core::{AgentKind, Command, Decision, Event};

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn pick<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u64) as usize].clone()
    }

    fn value(&mut self, depth: u32) -> Value {
        const KEYS: &[&str] = &[
            "id",
            "type",
            "subtype",
            "message",
            "content",
            "text",
            "delta",
            "event",
            "result",
            "error",
            "thread",
            "turn",
            "status",
            "item",
            "itemId",
            "changes",
            "path",
            "command",
            "params",
            "update",
            "sessionUpdate",
            "sessionId",
            "options",
            "kind",
            "optionId",
            "toolCall",
            "toolCallId",
            "rawInput",
            "stopReason",
            "usage",
            "user_message_uuid",
            "user_message_uuids",
            "is_error",
            "account",
            "requiresOpenaiAuth",
            "permissions",
            "models",
            "availableModels",
            "modes",
            "rateLimits",
            "primary",
            "usedPercent",
            "agentCapabilities",
        ];
        const WORDS: &[&str] = &[
            "",
            "text",
            "text_delta",
            "tool_use",
            "tool_result",
            "success",
            "init",
            "completed",
            "interrupted",
            "failed",
            "t1",
            "agentMessage",
            "fileChange",
            "commandExecution",
            "agent_message_chunk",
            "tool_call",
            "tool_call_update",
            "allow_once",
            "reject_once",
            "end_turn",
            "cancelled",
            "s1",
            "rejected",
        ];
        match self.below(if depth == 0 { 5 } else { 8 }) {
            0 => Value::Null,
            1 => json!(self.below(2) == 0),
            2 => json!(self.below(8)),
            3 | 4 => json!(self.pick(WORDS)),
            5 => (0..self.below(3)).map(|_| self.value(depth - 1)).collect(),
            _ => {
                let mut m = Map::new();
                for _ in 0..self.below(7) {
                    m.insert(self.pick(KEYS).into(), self.value(depth - 1));
                }
                Value::Object(m)
            }
        }
    }

    fn message(&mut self) -> Value {
        const METHODS: &[&str] = &[
            "turn/started",
            "turn/completed",
            "item/started",
            "item/completed",
            "item/agentMessage/delta",
            "error",
            "serverRequest/resolved",
            "thread/tokenUsage/updated",
            "account/rateLimits/updated",
            "session/update",
            "item/commandExecution/requestApproval",
            "item/fileChange/requestApproval",
            "session/request_permission",
            "item/permissions/requestApproval",
            "item/tool/requestUserInput",
            "x/y",
        ];
        const TYPES: &[&str] =
            &["assistant", "user", "result", "system", "stream_event", "rate_limit_event"];
        let mut m = self.value(3);
        if !m.is_object() {
            if self.below(4) == 0 {
                return m;
            }
            m = json!({});
        }
        match self.below(4) {
            0 => m["type"] = json!(self.pick(TYPES)),
            1 | 2 => {
                m["method"] = json!(self.pick(METHODS));
                m["params"] = self.value(3);
                if self.below(3) == 0 {
                    m["id"] = json!(self.below(12));
                }
            }
            _ if self.below(3) > 0 => m["id"] = json!(self.below(12)),
            // Nearly right messages reach further than random ones.
            _ => {
                let turn = json!({"id": self.pick(&["t1", "t1", "t2"]), "status": self.pick(&["completed", "failed", "?"])});
                return match self.below(3) {
                    0 | 1 => {
                        json!({"id": 3 + self.below(4), "result": {"turn": turn, "stopReason": "end_turn"}})
                    }
                    _ => json!({"method": "turn/completed", "params": {"turn": turn}}),
                };
            }
        }
        m
    }
}

#[test]
fn no_message_can_break_a_driver() {
    // SIPPY_SEEDS=200000 cargo test --release random   for a longer search
    let seeds = std::env::var("SIPPY_SEEDS").map_or(6000, |s| s.parse().unwrap());
    for kind in AgentKind::ALL {
        // Proof that the random input gets past the start of a session.
        let (mut finished, mut asked) = (0, 0);
        for seed in 1..=seeds {
            let mut rng = Rng(u64::wrapping_mul(seed, 0x9E37_79B9_7F4A_7C15));
            let mut driver = driver_for(&Spec::new(kind, "/w".into(), "/s".into()));
            let (mut sent, mut steered, mut ended) = (0, 0, 0);
            let mut questions: Vec<String> = Vec::new();
            let mut out = Out::new();
            driver.start(&mut out);
            // Every second time the session opens properly first.
            if seed % 2 == 0 && kind != AgentKind::Claude {
                for id in 1..=3 {
                    let session =
                        json!({"account": {}, "thread": {"id": "thr"}, "sessionId": "s1"});
                    driver.on_message(json!({"id": id, "result": session}), &mut out);
                }
                out.clear();
            }
            for _ in 0..rng.below(60) {
                match rng.below(9) {
                    0 => {
                        sent += 1;
                        driver.on_command(Command::Send("p".into()), &mut out);
                    }
                    1 if rng.below(3) == 0 => {
                        steered += 1;
                        driver.on_command(Command::Steer("s".into()), &mut out);
                    }
                    2 => driver.on_command(Command::Interrupt, &mut out),
                    3 => {
                        let id = questions.pop().unwrap_or_else(|| "3".into());
                        let decision = rng.pick(&[Decision::Allow, Decision::Deny("why".into())]);
                        driver.on_command(Command::Answer { id, decision }, &mut out);
                    }
                    _ => driver.on_message(rng.message(), &mut out),
                }
                for a in out.drain(..) {
                    match a {
                        Action::Emit(Event::TurnDone { .. }) => {
                            ended += 1;
                            finished += 1;
                        }
                        Action::Emit(Event::Approval(a)) => {
                            asked += 1;
                            questions.push(a.id);
                        }
                        _ => {}
                    }
                }
                assert!(ended <= sent + steered, "{kind} seed {seed}: more ends than prompts");
            }
            driver.on_exit(&mut out);
            ended +=
                out.iter().filter(|a| matches!(a, Action::Emit(Event::TurnDone { .. }))).count();
            assert!(
                (sent..=sent + steered).contains(&ended),
                "{kind} seed {seed}: {sent} prompts, {steered} additions, {ended} ends"
            );
        }
        assert!(finished > 500, "{kind}: only {finished} turns ended");
        assert!(asked > 500 || kind == AgentKind::Claude, "{kind}: only {asked} questions");
    }
}
