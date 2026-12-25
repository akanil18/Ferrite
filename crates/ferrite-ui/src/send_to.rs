//! "Send to…": a picker of places to send the selection, like File
//! Explorer's Send to menu: a shortcut on the desktop, a copy in Documents,
//! a zip next to it, or a copy on each removable drive (read on a thread
//! while the picker is open).

use std::path::{Path, PathBuf};

use egui::{Context, Rect};
use ferrite_core::drives::Kind;

use crate::drives_view::DrivesView;
use crate::palette::{Outcome, Picker};

/// Where the selection goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A shortcut to each item on the desktop.
    DesktopShortcut,
    /// A copy in this folder.
    CopyTo(PathBuf),
    /// A zip of the selection (Compress).
    Zip,
}

pub enum Picked {
    Open,
    Close,
    Send(Target),
}

pub struct SendTo {
    picker: Picker<Target>,
    drives: DrivesView,
}

impl SendTo {
    pub fn new(now: f64) -> Self {
        let mut drives = DrivesView::default();
        drives.refresh(now);
        Self {
            picker: Picker::new("Send to…"),
            drives,
        }
    }

    pub fn ui(&mut self, ctx: &Context, screen: Rect, home: Option<&Path>) -> Picked {
        self.drives.pump();
        let removable: Vec<(PathBuf, String)> = self
            .drives
            .drives
            .iter()
            .filter(|d| d.kind == Kind::Removable)
            .map(|d| (d.root.clone(), d.title()))
            .collect();
        let items = targets(home, &removable);
        match self.picker.ui(ctx, screen, &items, |_| None) {
            Outcome::Open => Picked::Open,
            Outcome::Close => Picked::Close,
            Outcome::Run(target) => Picked::Send(target),
        }
    }
}

/// The picker's rows: desktop shortcut, Documents, zip, then each drive.
pub fn targets(home: Option<&Path>, removable: &[(PathBuf, String)]) -> Vec<(Target, String)> {
    let mut items = vec![(
        Target::DesktopShortcut,
        "Desktop (create shortcut)".to_owned(),
    )];
    if let Some(home) = home {
        let documents = ferrite_core::places::special_folders(home)
            .into_iter()
            .find(|(title, _)| *title == "Documents");
        if let Some((_, dir)) = documents {
            items.push((Target::CopyTo(dir), "Documents (copy)".to_owned()));
        }
    }
    items.push((Target::Zip, "Compressed (zipped) folder".to_owned()));
    for (root, title) in removable {
        items.push((Target::CopyTo(root.clone()), format!("{title} (copy)")));
    }
    items
}

/// The desktop folder under `home`.
pub fn desktop(home: &Path) -> PathBuf {
    ferrite_core::places::special_folders(home)
        .into_iter()
        .find(|(title, _)| *title == "Desktop")
        .map_or_else(|| home.join("Desktop"), |(_, dir)| dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_list_desktop_documents_zip_and_drives() {
        let home = Path::new("/home/me");
        let usb = vec![(PathBuf::from("E:\\"), "STICK (E:)".to_owned())];
        let items = targets(Some(home), &usb);
        let titles: Vec<&str> = items.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Desktop (create shortcut)",
                "Documents (copy)",
                "Compressed (zipped) folder",
                "STICK (E:) (copy)"
            ]
        );
        assert_eq!(items[1].0, Target::CopyTo(home.join("Documents")));
        assert_eq!(desktop(home), home.join("Desktop"));
    }
}
