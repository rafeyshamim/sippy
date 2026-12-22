use serde_json::{Value, json};
use sippy_core::{Command, Event, FailKind, Outcome, Usage};

/// What a driver wants done.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Write one JSON line to the agent.
    Write(Value),
    Emit(Event),
    /// Send SIGINT to the agent.
    Signal,
    /// The session cannot work: end the program.
    Close,
}

pub type Out = Vec<Action>;

pub trait Driver: Send {
    fn start(&mut self, out: &mut Out);
    fn on_message(&mut self, msg: Value, out: &mut Out);
    /// Never called with [`Command::Stop`]; the runner handles that.
    fn on_command(&mut self, cmd: Command, out: &mut Out);
    /// The program ended. Must finish a turn that is still open.
    fn on_exit(&mut self, out: &mut Out);
}

pub fn emit(out: &mut Out, e: Event) {
    out.push(Action::Emit(e));
}

pub fn done(out: &mut Out, outcome: Outcome, usage: Usage, more: bool) {
    emit(out, Event::TurnDone { outcome, usage, more, heard: 0 });
}

pub fn failed(kind: FailKind, message: impl Into<String>) -> Outcome {
    Outcome::Failed { kind, message: message.into() }
}

pub fn died(interrupting: bool) -> Outcome {
    if interrupting {
        Outcome::Interrupted
    } else {
        failed(FailKind::Died, "the agent program ended in the middle of a turn")
    }
}

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

pub fn owned(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::to_owned)
}

/// JSON-RPC request ids may be strings or numbers. This text form keeps them apart.
pub fn id_text(id: &Value) -> String {
    id.to_string()
}

pub fn not_supported(id: &Value, method: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("sippy does not support {method}")}})
}
