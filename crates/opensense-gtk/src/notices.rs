//! In-app notices displayed as banners above the active page.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    #[allow(dead_code)] // Kept for notice-info styling parity with opensense-app.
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

    pub fn dismiss_message(&mut self, message: &str) {
        self.items.retain(|n| n.message != message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_caps_at_three_and_dismisses() {
        let mut notices = Notices::default();
        let first = notices.show("T", "m1", Severity::Informational).unwrap();
        assert!(notices.show("T", "m1", Severity::Warning).is_none());
        let second = notices.show("T", "m2", Severity::Success).unwrap();
        let _third = notices.show("T", "m3", Severity::Warning).unwrap();
        let fourth = notices.show("T", "m4", Severity::Error).unwrap();

        assert_eq!(notices.items().len(), 3);
        assert_eq!(notices.items()[0].id, fourth.id);
        assert!(notices.items().iter().all(|n| n.id != first.id));

        notices.dismiss(second.id);
        assert_eq!(notices.items().len(), 2);
        notices.dismiss_message("m4");
        assert_eq!(notices.items().len(), 1);
        assert_eq!(notices.items()[0].message, "m3");
    }
}
