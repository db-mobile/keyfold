//! Questions the backend asks while it connects (CONCEPT 11, "Connection
//! reach"): the passphrase of an SSH key, a password that is not stored,
//! the rounds of a keyboard-interactive login.
//!
//! A question goes to the webview as the event `connect:prompt` with an
//! id; the dialog answers with the command `connect_answer`. A question
//! nobody answers within two minutes counts as declined, and the event
//! `connect:prompt-closed` takes the dialog away. Answers are handed to
//! the login that asked and are stored nowhere.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use keyfold_core::prompt::{Answer, Prompter, Question};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

const PATIENCE: Duration = Duration::from_secs(120);

/// The questions in flight, by id.
#[derive(Default)]
struct Waiting {
    next: AtomicU64,
    open: Mutex<HashMap<u64, oneshot::Sender<Option<Vec<String>>>>>,
}

impl Waiting {
    fn register(&self) -> (u64, oneshot::Receiver<Option<Vec<String>>>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        if let Ok(mut open) = self.open.lock() {
            open.insert(id, tx);
        }
        (id, rx)
    }

    /// Hand an answer to the question it belongs to. `false`: there is no
    /// such question (any more).
    fn answer(&self, id: u64, answers: Option<Vec<String>>) -> bool {
        let sender = self.open.lock().ok().and_then(|mut open| open.remove(&id));
        sender.is_some_and(|tx| tx.send(answers).is_ok())
    }
}

static WAITING: OnceLock<Waiting> = OnceLock::new();
static APP: OnceLock<AppHandle> = OnceLock::new();

fn waiting() -> &'static Waiting {
    WAITING.get_or_init(Waiting::default)
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct FieldDto {
    label: String,
    echo: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PromptDto {
    id: u64,
    title: String,
    instructions: String,
    fields: Vec<FieldDto>,
}

/// The user at the app's window.
struct Window;

impl Prompter for Window {
    fn ask(&self, question: Question) -> Answer<'_> {
        Box::pin(async move {
            let app = APP.get()?;
            let (id, answer) = waiting().register();
            let dto = PromptDto {
                id,
                title: question.title,
                instructions: question.instructions,
                fields: question
                    .fields
                    .into_iter()
                    .map(|f| FieldDto {
                        label: f.label,
                        echo: f.echo,
                    })
                    .collect(),
            };
            if let Err(e) = app.emit("connect:prompt", dto) {
                tracing::warn!("a login question could not be shown: {e}");
                waiting().answer(id, None);
                return None;
            }
            match tokio::time::timeout(PATIENCE, answer).await {
                Ok(Ok(answers)) => answers,
                _ => {
                    waiting().answer(id, None);
                    let _ = app.emit("connect:prompt-closed", id);
                    None
                }
            }
        })
    }
}

/// Make the app's window the one a login asks. Called once at startup.
pub fn install(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

/// Whom a connect may ask; `None` before the window exists.
pub fn prompter() -> Option<Arc<dyn Prompter>> {
    APP.get().map(|_| Arc::new(Window) as Arc<dyn Prompter>)
}

/// The dialog's answer to the question `id`: the fields in order, or
/// nothing when the user closed it.
#[tauri::command]
pub fn connect_answer(id: u64, answers: Option<Vec<String>>) -> Result<(), String> {
    if waiting().answer(id, answers) {
        Ok(())
    } else {
        Err("that question is no longer open".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_answer_reaches_its_question_once() {
        let w = Waiting::default();
        let (first, rx_first) = w.register();
        let (second, rx_second) = w.register();
        assert_ne!(first, second);
        assert!(w.answer(second, Some(vec!["s3cret".into()])));
        assert!(w.answer(first, None));
        assert_eq!(rx_second.await.unwrap(), Some(vec!["s3cret".to_string()]));
        assert_eq!(rx_first.await.unwrap(), None);
        // answered questions are gone, unknown ones never were
        assert!(!w.answer(second, None));
        assert!(!w.answer(99, None));
        // a login that gave up no longer listens
        let (third, rx_third) = w.register();
        drop(rx_third);
        assert!(!w.answer(third, None));
    }
}
