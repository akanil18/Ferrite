//! A server's questions reach the user, and the answers open its folders.
//! In a process of its own: the connector is shared by the whole program.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers, RawInput, Rect, pos2, vec2};
use ferrite_core::remote::{self, Backend, Connector, Location, Question, testing};
use ferrite_ui::app::FerriteApp;

/// Wants its key trusted, then the right password.
struct Guarded {
    dir: PathBuf,
    state: Mutex<(VecDeque<Question>, bool, Option<String>)>,
}

impl Connector for Guarded {
    fn connect(&self, at: &Location) -> io::Result<Arc<dyn Backend>> {
        let mut state = self.state.lock().unwrap();
        let server = at.root();
        let question = match (state.1, state.2.as_deref()) {
            (false, _) => Question::TrustHost {
                server,
                fingerprint: "SHA256:abc".into(),
            },
            // Spaces at the ends belong to a password.
            (true, Some(" secret ")) => return Ok(testing::folder(&self.dir)),
            (true, typed) => Question::Password {
                server,
                rejected: typed.is_some(),
            },
        };
        state.0.push_back(question);
        Err(io::ErrorKind::PermissionDenied.into())
    }
    fn question(&self) -> Option<Question> {
        self.state.lock().unwrap().0.pop_front()
    }
    fn forget(&self, _: &Question) {
        self.state.lock().unwrap().0.clear();
    }
    fn answer(&self, question: &Question, text: &str) {
        let mut state = self.state.lock().unwrap();
        state.0.clear();
        match question {
            Question::TrustHost { .. } => state.1 = true,
            _ => state.2 = Some(text.to_owned()),
        }
    }
}

struct Screen {
    app: FerriteApp,
    ctx: egui::Context,
    time: f64,
}

impl Screen {
    /// Draws one frame and returns the text on it.
    fn frame(&mut self, events: Vec<Event>) -> String {
        self.time += 0.2;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1240.0, 740.0))),
            time: Some(self.time),
            events,
            ..RawInput::default()
        };
        let output = self.ctx.run_ui(input, |ui| self.app.ui(ui));
        let mut text = String::new();
        for shape in output.shapes {
            collect(&shape.shape, &mut text);
        }
        text
    }

    /// Draws until `wanted` is on the screen.
    fn wait_for(&mut self, wanted: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = self.frame(Vec::new());
            if text.contains(wanted) {
                return text;
            }
            assert!(Instant::now() < deadline, "no {wanted:?} in {text}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn enter(&mut self) {
        self.frame(vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
    }
}

fn collect(shape: &egui::Shape, text: &mut String) {
    match shape {
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, text)),
        egui::Shape::Text(t) => {
            text.push_str(t.galley.text());
            text.push('\n');
        }
        _ => {}
    }
}

#[test]
fn asks_and_opens_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("srv")).unwrap();
    std::fs::write(tmp.path().join("srv/report.txt"), "all good").unwrap();
    remote::install(Arc::new(Guarded {
        dir: tmp.path().to_path_buf(),
        state: Mutex::default(),
    }));
    let start = PathBuf::from("sftp://me@host/srv");
    let ctx = egui::Context::default();
    ferrite_ui::theme::apply(&ctx);
    let mut screen = Screen {
        app: FerriteApp::new(|| {}, start, None),
        ctx,
        time: 0.0,
    };

    let text = screen.wait_for("Is this the right server");
    assert!(
        text.contains("SHA256:abc") && text.contains("Connect (Y)"),
        "{text}"
    );
    screen.enter();
    screen.wait_for("Password…");
    screen.frame(vec![Event::Text("wrong".into())]);
    let text = screen.frame(Vec::new());
    assert!(!text.contains("wrong") && text.contains("•••••"), "{text}");
    screen.enter();
    screen.wait_for("Wrong password. Try again");
    screen.frame(vec![Event::Text(" secret ".into())]);
    screen.enter();
    let text = screen.wait_for("all good");
    assert!(text.contains("report.txt"), "{text}");
    assert!(!text.contains("Password…"), "answered once: {text}");
}
