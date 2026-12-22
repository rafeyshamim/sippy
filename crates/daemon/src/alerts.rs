//! Messages to the user when nobody is looking: over Telegram, or by mail.

mod keys;
mod post;

pub use keys::{Email, Keys, Secret, Settings, Telegram, good_address};
pub use post::{Failure, curl, mail, message, telegram};
