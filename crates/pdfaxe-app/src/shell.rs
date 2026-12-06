//! The app's conversations with the operating system: file pickers, the
//! "unsaved changes" question, and handing a URL to the default browser.
//!
//! They sit behind a trait so the save, close and open flows - where a wrong
//! branch loses someone's work - can be driven by tests, with scripted
//! answers, instead of waiting for a person to click through them.

use std::path::{Path, PathBuf};

use eframe::egui;

/// Answer to "you have unsaved changes".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsaved {
    Save,
    Discard,
    Cancel,
}

/// Answer to "redaction boxes are drawn but not burned" when saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unburned {
    /// Burn them, then save.
    Burn,
    /// Save the file as it is - nothing redacted - and keep the boxes.
    SaveAsIs,
    Cancel,
}

pub trait Shell {
    fn pick_pdf(&mut self) -> Option<PathBuf>;
    fn pick_save_pdf(&mut self, suggested_name: &str, dir: Option<&Path>) -> Option<PathBuf>;
    fn pick_folder(&mut self) -> Option<PathBuf>;
    /// A PNG or JPEG to place on a page.
    fn pick_image(&mut self) -> Option<PathBuf>;
    /// Ask what to do with unsaved work in `name` before `doing` (e.g.
    /// "closing", "opening another file").
    fn ask_unsaved(&mut self, name: &str, doing: &str) -> Unsaved;
    /// `boxes` redaction boxes are drawn but not burned, and the document
    /// is about to be saved. A box on screen is not a redaction; nobody
    /// should find that out after sending the file.
    fn ask_unburned(&mut self, boxes: usize) -> Unburned;
    /// Ask the default browser to open `url`. This is the only way anything
    /// leaves the app, and the app itself still connects to nothing.
    fn open_url(&mut self, ctx: &egui::Context, url: &str);
}

/// Native Windows dialogs.
pub struct NativeShell;

impl Shell for NativeShell {
    fn pick_pdf(&mut self) -> Option<PathBuf> {
        rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_file()
    }

    fn pick_save_pdf(&mut self, suggested_name: &str, dir: Option<&Path>) -> Option<PathBuf> {
        let mut dialog = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).set_file_name(suggested_name);
        if let Some(dir) = dir {
            dialog = dialog.set_directory(dir);
        }
        dialog.save_file()
    }

    fn pick_folder(&mut self) -> Option<PathBuf> {
        rfd::FileDialog::new().pick_folder()
    }

    fn pick_image(&mut self) -> Option<PathBuf> {
        rfd::FileDialog::new().add_filter("Picture", &["png", "jpg", "jpeg"]).pick_file()
    }

    fn ask_unsaved(&mut self, name: &str, doing: &str) -> Unsaved {
        let choice = rfd::MessageDialog::new()
            .set_title("Unsaved changes")
            .set_description(format!("Save changes to {name} before {doing}?"))
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();
        match choice {
            rfd::MessageDialogResult::Yes => Unsaved::Save,
            rfd::MessageDialogResult::No => Unsaved::Discard,
            _ => Unsaved::Cancel,
        }
    }

    fn ask_unburned(&mut self, boxes: usize) -> Unburned {
        let choice = rfd::MessageDialog::new()
            .set_title("Redaction boxes are not burned yet")
            .set_description(format!(
                "{boxes} redaction box(es) are drawn but not burned. Until they are burned,                  everything under them is still in the file.

                 Yes — burn them, then save.
                 No — save without redacting.
                 Cancel — go back."
            ))
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();
        match choice {
            rfd::MessageDialogResult::Yes => Unburned::Burn,
            rfd::MessageDialogResult::No => Unburned::SaveAsIs,
            _ => Unburned::Cancel,
        }
    }

    fn open_url(&mut self, ctx: &egui::Context, url: &str) {
        ctx.open_url(egui::OpenUrl::new_tab(url));
    }
}

/// Scripted answers for tests. Every call is logged; a picker with nothing
/// queued answers "cancelled", and a question with no queued answer fails
/// the test - no flow may reach a prompt by accident.
#[cfg(test)]
pub mod scripted {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    #[derive(Default)]
    pub struct Script {
        pub open: VecDeque<PathBuf>,
        pub save: VecDeque<PathBuf>,
        pub folder: VecDeque<PathBuf>,
        pub image: VecDeque<PathBuf>,
        pub unsaved: VecDeque<Unsaved>,
        pub unburned: VecDeque<Unburned>,
        pub urls: Vec<String>,
        pub log: Vec<String>,
    }

    #[derive(Clone, Default)]
    pub struct ScriptedShell(pub Rc<RefCell<Script>>);

    impl Shell for ScriptedShell {
        fn pick_pdf(&mut self) -> Option<PathBuf> {
            let mut s = self.0.borrow_mut();
            s.log.push("pick_pdf".into());
            s.open.pop_front()
        }

        fn pick_save_pdf(&mut self, suggested_name: &str, _dir: Option<&Path>) -> Option<PathBuf> {
            let mut s = self.0.borrow_mut();
            s.log.push(format!("pick_save_pdf({suggested_name})"));
            s.save.pop_front()
        }

        fn pick_folder(&mut self) -> Option<PathBuf> {
            let mut s = self.0.borrow_mut();
            s.log.push("pick_folder".into());
            s.folder.pop_front()
        }

        fn pick_image(&mut self) -> Option<PathBuf> {
            let mut s = self.0.borrow_mut();
            s.log.push("pick_image".into());
            s.image.pop_front()
        }

        fn ask_unsaved(&mut self, name: &str, doing: &str) -> Unsaved {
            let mut s = self.0.borrow_mut();
            s.log.push(format!("ask_unsaved({name}, {doing})"));
            s.unsaved
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected unsaved-changes prompt for {name} before {doing}"))
        }

        fn ask_unburned(&mut self, boxes: usize) -> Unburned {
            let mut s = self.0.borrow_mut();
            s.log.push(format!("ask_unburned({boxes})"));
            s.unburned
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected unburned-redaction prompt for {boxes} box(es)"))
        }

        fn open_url(&mut self, _ctx: &egui::Context, url: &str) {
            let mut s = self.0.borrow_mut();
            s.log.push(format!("open_url({url})"));
            s.urls.push(url.to_owned());
        }
    }
}
