//! Questions the backend asks the user while it connects (CONCEPT 11,
//! "Connection reach"): the passphrase of a key file, a password that is
//! not stored, the rounds of a keyboard-interactive SSH login.
//!
//! The core only knows the trait. The desktop shell answers with a dialog,
//! the CLI with the terminal; a test or a script has no one to ask, and a
//! login that needs an answer then fails with a message that says so.

use std::future::Future;
use std::pin::Pin;

/// One thing to type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: String,
    /// Whether what is typed may be shown; `false` for a secret.
    pub echo: bool,
}

/// A question with one or more fields, asked and answered as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    /// What the fields are for; may be empty.
    pub instructions: String,
    pub fields: Vec<Field>,
}

impl Question {
    /// A question for one secret.
    pub fn secret(title: impl Into<String>, instructions: impl Into<String>, label: impl Into<String>) -> Question {
        Question {
            title: title.into(),
            instructions: instructions.into(),
            fields: vec![Field {
                label: label.into(),
                echo: false,
            }],
        }
    }
}

/// The answers in the order of the fields; `None` when the user declined.
pub type Answer<'a> = Pin<Box<dyn Future<Output = Option<Vec<String>>> + Send + 'a>>;

/// Someone who can be asked. Answers are used for the login at hand and
/// kept in memory for the session at most; nothing here stores them.
pub trait Prompter: Send + Sync {
    fn ask(&self, question: Question) -> Answer<'_>;
}
