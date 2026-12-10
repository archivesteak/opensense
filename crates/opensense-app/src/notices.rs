//! In-app notices, shown as info bars above the page (C#'s `NotificationService`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Informational,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub id: u64,
    pub title: String,
    pub message: String,
    pub severity: Severity,
}

#[derive(Default)]
pub struct Notices {
    items: Vec<Notice>,
    next: u64,
}

const MAX_NOTICES: usize = 3;

impl Notices {
    pub fn items(&self) -> &[Notice] {
        &self.items
    }

    /// Adds a notice on top (the oldest beyond three go); the notice added, or `None` when one already says this.
    pub fn show(&mut self, title: impl Into<String>, message: impl Into<String>, severity: Severity) -> Option<Notice> {
        let message = message.into();
        if self.items.iter().any(|n| n.message == message) {
            return None;
        }
        self.next += 1;
        let notice = Notice {
            id: self.next,
            title: title.into(),
            message,
            severity,
        };
        self.items.insert(0, notice.clone());
        self.items.truncate(MAX_NOTICES);
        Some(notice)
    }

    pub fn dismiss(&mut self, id: u64) {
        self.items.retain(|n| n.id != id);
    }

    /// Removes the notice showing `message`, once what it reported is over.
    pub fn dismiss_message(&mut self, message: &str) {
        self.items.retain(|n| n.message != message);
    }
}
