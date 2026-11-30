//! The conformance suite against an app that reports its input the way the
//! fixture app does, with its last key release late: each check must read
//! everything its own input causes, so the next check starts clean.

use devlanes_gui_host::Echo;
use devlanes_gui_host::conformance::{self, AppEvent, Probe};
use devlanes_gui_proto::{KeyCode, WindowId, keys};

use super::*;

/// A probe over the test pattern that reports what the fixture app prints:
/// a key down, its text and its release for each typed character, keys as
/// they go down and up, and the upper case letter for a letter pressed with
/// Shift. The release of a text's last key comes one call later, as a line
/// printed just after the text can be read after it.
struct FixtureLike {
    pattern: TestPatternHandle,
    window: WindowId,
    seen: usize,
    shift: bool,
    late: Vec<AppEvent>,
}

impl FixtureLike {
    /// A probe of the pattern's first window, from now on.
    fn new(pattern: TestPatternHandle) -> Self {
        let window = pattern.first_window();
        let seen = pattern.echoes().len();
        Self {
            pattern,
            window,
            seen,
            shift: false,
            late: Vec::new(),
        }
    }
}

/// The key that types `c` on a US keyboard, for the characters the suite's
/// basic text uses.
fn key_of(c: char) -> Option<KeyCode> {
    let byte = u8::try_from(c).ok()?;
    match byte {
        b' ' => Some(keys::SPACE),
        b'0'..=b'9' => keys::digit(byte),
        _ => keys::letter(byte),
    }
}

impl Probe for FixtureLike {
    /// What the app printed since the last call.
    async fn events(&mut self) -> Vec<AppEvent> {
        let mut out = std::mem::take(&mut self.late);
        let echoes = self.pattern.echoes();
        let new = echoes.get(self.seen..).unwrap_or_default().to_vec();
        self.seen = echoes.len();
        for echo in new {
            match echo {
                Echo::Pressed {
                    window, position, ..
                } if window == self.window => out.push(AppEvent::Pressed(position)),
                Echo::Resized { window, size } if window == self.window => {
                    out.push(AppEvent::Resized(size));
                }
                Echo::Key { window, code, down } if window == self.window => {
                    if code == keys::SHIFT_LEFT {
                        self.shift = down;
                    }
                    out.push(AppEvent::Key { code, down });
                    if down && self.shift && Some(code) == keys::letter(b'a') {
                        out.push(AppEvent::Text("A".into()));
                    }
                }
                Echo::Text { window, text } if window == self.window => {
                    let count = text.chars().count();
                    for (at, c) in text.chars().enumerate() {
                        let code = key_of(c);
                        if let Some(code) = code {
                            out.push(AppEvent::Key { code, down: true });
                        }
                        out.push(AppEvent::Text(c.to_string()));
                        if let Some(code) = code {
                            let up = AppEvent::Key { code, down: false };
                            if at + 1 == count {
                                self.late.push(up);
                            } else {
                                out.push(up);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if out.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        out
    }
}

/// The basic checks, then the physical keys: the release of the basic
/// text's last key comes late, and the key check still reads only its own
/// keys.
#[tokio::test(start_paused = true)]
async fn each_check_reads_what_its_own_input_causes() {
    let host = Host::default().await;
    let (tool, mut events) = host.tool("suite").await;
    let mut app = FixtureLike::new(host.pattern.clone());
    conformance::run(&tool, &mut events, &mut app)
        .await
        .expect("the basic checks pass");
    let window = tool
        .welcome()
        .windows
        .iter()
        .find(|w| w.id == app.window)
        .cloned()
        .expect("the pattern's window");
    conformance::check_keys(&tool, &window, &mut app)
        .await
        .expect("the keys arrive in order");
    tool.close();
    host.stop().await;
}
