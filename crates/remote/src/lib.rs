//! sippy on a phone: a small web page over HTTPS, for the own network only.
//!
//! This is a separate process. It is a client of the daemon like the terminal interface,
//! so nothing that faces the network has the agents or the database in its hands.
//!
//! Getting in takes two things: a token that a phone gets once by scanning the laptop's
//! screen, and a fresh six-digit code from its authenticator app. Without the token a
//! code cannot even be tried.

mod code;
mod http;
mod server;
mod state;

pub use server::{running, serve, stop};
pub use state::{Safe, State, local_name, now, safe};

/// A QR code for a dark or a light terminal.
pub fn qr(text: &str) -> anyhow::Result<String> {
    use qrcode::{QrCode, render::unicode::Dense1x2};
    let code = QrCode::new(text.as_bytes()).map_err(|e| anyhow::anyhow!("no QR code: {e}"))?;
    let code = code.render::<Dense1x2>().build();
    // Black on white, whatever the colors of the terminal; not every scanner reads the opposite.
    Ok(code.lines().map(|l| format!("\x1b[38;5;16;48;5;231m{l}\x1b[0m\n")).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_qr_code_is_dark_on_light() {
        let code = super::qr("https://example.org").unwrap();
        // The edge is empty, so it has the color of the background.
        let edge = code.lines().next().unwrap();
        let blank = edge.strip_prefix("\x1b[38;5;16;48;5;231m").unwrap();
        assert!(blank.strip_suffix("\x1b[0m").unwrap().chars().all(|c| c == ' '));
        assert!(code.contains("█▀▀▀▀▀█"));
    }
}
