//! `devlanes-gui-fixture`: a test app for the GUI hosts. It opens a window
//! that draws the colour grid of `devlanes_gui_host::pattern` over all of
//! it, prints each input event, text commit and resize as a line on
//! standard output, and takes commands on standard input. See the README
//! for both line formats. Never shipped.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::num::NonZeroU32;
use std::rc::Rc;

use devlanes_gui_host::pattern::draw_grid;
use devlanes_gui_proto::Size;
use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy, OwnedDisplayHandle};
use winit::keyboard::{ModifiersState, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

/// The size of the first window when `--size` is not given.
const DEFAULT_SIZE: (u32, u32) = (320, 200);

/// The side of each square of the draw count along the bottom edge, large
/// enough for H.264 to keep each one black or white.
const COUNTER_SQUARE: usize = 8;

/// A command read from standard input.
#[derive(Debug)]
enum Line {
    /// Open another main window.
    Open(u32, u32),
    /// Open a popup of a window at an offset (X11 only).
    Popup {
        parent: usize,
        x: i32,
        y: i32,
        size: (u32, u32),
    },
    /// Close a window as the app.
    Close(usize),
    /// Start a move of a window with its next left press, as a title bar does.
    Drag(usize),
    /// Set the clipboard text.
    Copy(String),
    /// Print the clipboard text.
    Paste,
    /// Exit.
    Quit,
    /// Something else.
    Unknown(String),
}

/// One open window.
struct Open {
    /// Its number in the printed lines, from 1.
    number: usize,
    window: Rc<Window>,
    surface: Option<Surface<OwnedDisplayHandle, Rc<Window>>>,
    /// Where the pointer last was, for press lines.
    pointer: PhysicalPosition<f64>,
    /// The next left press starts a move.
    drag: bool,
    /// A press came and the window has not drawn since: with
    /// `--focus-delay`, keys now are dropped, as toolkits that move focus a
    /// frame after the click drop them.
    focusing: bool,
    /// Pictures drawn so far.
    draws: u32,
    /// The grid's pixels for the size it was drawn at.
    grid: Option<((u32, u32), Vec<u32>)>,
}

/// The app.
struct App {
    first_size: (u32, u32),
    title: String,
    /// `--focus-delay`: see [`Open::focusing`].
    focus_delay: bool,
    /// `--decorations`: main windows ask for the window manager's frame.
    decorations: bool,
    /// `--animate`: windows draw again as soon as the display lets them.
    animate: bool,
    /// `--inactive`: windows open without taking the focus.
    inactive: bool,
    context: Option<Context<OwnedDisplayHandle>>,
    windows: HashMap<WindowId, Open>,
    next: usize,
    clipboard: Option<arboard::Clipboard>,
}

/// Prints `line` and flushes, since a test reads it through a pipe.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    // A test that stopped reading has nothing to learn any more.
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// Parses `WIDTHxHEIGHT`.
fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (width, height) = text.split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// Reads one command line.
fn parse_line(line: &str) -> Line {
    let mut words = line.split_whitespace();
    let command = words.next().unwrap_or_default();
    let rest: Vec<&str> = words.collect();
    let number = |at: usize| rest.get(at).and_then(|word| word.parse::<i64>().ok());
    match command {
        "open" => match rest.first().and_then(|size| parse_size(size)) {
            Some((width, height)) => Line::Open(width, height),
            None => Line::Open(DEFAULT_SIZE.0, DEFAULT_SIZE.1),
        },
        "popup" => match (
            number(0),
            number(1),
            number(2),
            rest.get(3).and_then(|s| parse_size(s)),
        ) {
            (Some(parent), Some(x), Some(y), Some(size)) => Line::Popup {
                parent: parent as usize,
                x: x as i32,
                y: y as i32,
                size,
            },
            _ => Line::Unknown(line.to_owned()),
        },
        "close" => match number(0) {
            Some(window) => Line::Close(window as usize),
            None => Line::Unknown(line.to_owned()),
        },
        "drag" => match number(0) {
            Some(window) => Line::Drag(window as usize),
            None => Line::Unknown(line.to_owned()),
        },
        "copy" => Line::Copy(
            line.trim_start()
                .trim_start_matches("copy")
                .trim_start()
                .to_owned(),
        ),
        "paste" => Line::Paste,
        "quit" => Line::Quit,
        _ => Line::Unknown(line.to_owned()),
    }
}

/// The word for a mouse button.
fn button_word(button: MouseButton) -> String {
    match button {
        MouseButton::Left => "left".into(),
        MouseButton::Right => "right".into(),
        MouseButton::Middle => "middle".into(),
        MouseButton::Back => "back".into(),
        MouseButton::Forward => "forward".into(),
        MouseButton::Other(other) => format!("button{other}"),
    }
}

/// The words for the modifiers held, `none` for none.
fn modifier_words(state: ModifiersState) -> String {
    let words: Vec<&str> = [
        (state.shift_key(), "shift"),
        (state.control_key(), "ctrl"),
        (state.alt_key(), "alt"),
        (state.super_key(), "super"),
    ]
    .into_iter()
    .filter_map(|(held, word)| held.then_some(word))
    .collect();
    if words.is_empty() {
        "none".into()
    } else {
        words.join(" ")
    }
}

impl App {
    /// Opens a main window of `size`, or a popup when `popup` says of which
    /// window and where.
    fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        size: (u32, u32),
        popup: Option<(usize, i32, i32)>,
    ) {
        let number = self.next;
        // No decorations by default: a title bar the toolkit draws would be
        // part of the window the host reports, and the grid must cover all
        // of it. `--decorations` asks for them, for an X11 window that wants
        // the window manager's frame, which lies outside the window.
        let mut attributes = WindowAttributes::default()
            .with_title(format!("{} {number}", self.title))
            .with_inner_size(PhysicalSize::new(size.0, size.1))
            .with_decorations(self.decorations && popup.is_none())
            .with_active(!self.inactive);
        attributes = platform::app_id(attributes);
        if let Some((parent, x, y)) = popup {
            let Some(parent) = self.windows.values().find(|w| w.number == parent) else {
                say(&format!("error no window {parent}"));
                return;
            };
            let at = parent.window.outer_position().unwrap_or_default();
            match platform::popup(
                event_loop,
                attributes,
                PhysicalPosition::new(at.x + x, at.y + y),
            ) {
                Some(popup) => attributes = popup,
                None => {
                    say("error popups need X11");
                    return;
                }
            }
        }
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Rc::new(window),
            Err(error) => {
                say(&format!("error cannot open a window: {error}"));
                return;
            }
        };
        self.next += 1;
        let surface = self
            .context
            .as_ref()
            .and_then(|context| Surface::new(context, window.clone()).ok());
        let inner = window.inner_size();
        say(&format!("opened {number} {} {}", inner.width, inner.height));
        platform::paired_text(&window, number);
        window.request_redraw();
        self.windows.insert(
            window.id(),
            Open {
                number,
                window,
                surface,
                pointer: PhysicalPosition::new(0.0, 0.0),
                drag: false,
                focusing: false,
                draws: 0,
                grid: None,
            },
        );
    }

    /// Draws the grid over all of window `id`.
    fn draw(&mut self, id: WindowId) {
        let Some(open) = self.windows.get_mut(&id) else {
            return;
        };
        let size = open.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        let Some(surface) = open.surface.as_mut() else {
            return;
        };
        // Kept per size, so an animating window does not draw the grid anew
        // for every picture.
        let wanted = (size.width, size.height);
        if open.grid.as_ref().is_none_or(|(at, _)| *at != wanted) {
            let grid = draw_grid(Size::new(size.width, size.height));
            let (pixels, _) = grid.as_chunks::<4>();
            let pixels = pixels
                .iter()
                .map(|[b, g, r, _]| u32::from(*r) << 16 | u32::from(*g) << 8 | u32::from(*b))
                .collect();
            open.grid = Some((wanted, pixels));
        }
        let Some((_, grid)) = open.grid.as_ref() else {
            return;
        };
        let animate = self.animate;
        open.draws = open.draws.wrapping_add(1);
        let draws = open.draws;
        let window = open.window.clone();
        let drawn = surface.resize(width, height).and_then(|()| {
            let mut buffer = surface.buffer_mut()?;
            buffer.copy_from_slice(grid);
            if animate {
                // A white band that moves a little with each picture, so
                // every picture changes a sizeable part of the window.
                let width = size.width as usize;
                let start = (draws as usize * 8) % width;
                for row in buffer.chunks_mut(width) {
                    for pixel in row.iter_mut().skip(start).take(64) {
                        *pixel = 0x00ff_ffff;
                    }
                }
            }
            // The draw count as bits in squares of COUNTER_SQUARE pixels
            // along the bottom edge, white for 1, so every picture differs
            // from the one before, a codec that skips unchanged pictures
            // still sends it, and a lossy codec keeps it readable. The grid
            // checks look only at the cells' centres.
            let (width, height) = (size.width as usize, size.height as usize);
            let square = COUNTER_SQUARE.min(height);
            for bit in 0..32.min(width / COUNTER_SQUARE) {
                let colour = if draws >> bit & 1 == 1 {
                    0x00ff_ffff
                } else {
                    0
                };
                for row in height - square..height {
                    let start = row * width + bit * COUNTER_SQUARE;
                    buffer[start..start + COUNTER_SQUARE].fill(colour);
                }
            }
            // Asks for a frame callback with the picture, so the next redraw
            // waits for the display, as a toolkit's does.
            window.pre_present_notify();
            buffer.present()
        });
        if let Err(error) = drawn {
            say(&format!("error cannot draw: {error}"));
        }
    }

    /// Handles a command line.
    fn command(&mut self, event_loop: &ActiveEventLoop, line: Line) {
        match line {
            Line::Open(width, height) => self.open(event_loop, (width, height), None),
            Line::Popup { parent, x, y, size } => self.open(event_loop, size, Some((parent, x, y))),
            Line::Drag(number) => match self.windows.values_mut().find(|w| w.number == number) {
                Some(open) => {
                    open.drag = true;
                    say(&format!("armed {number}"));
                }
                None => say(&format!("error no window {number}")),
            },
            Line::Close(number) => {
                let id = self
                    .windows
                    .iter()
                    .find(|(_, w)| w.number == number)
                    .map(|(id, _)| *id);
                if let Some(id) = id {
                    self.windows.remove(&id);
                    say(&format!("closed {number}"));
                }
                if self.windows.is_empty() {
                    event_loop.exit();
                }
            }
            Line::Copy(text) => {
                let copied = self
                    .clipboard()
                    .map(|clipboard| clipboard.set_text(text.clone()).map_err(|e| e.to_string()));
                match copied {
                    Some(Ok(())) => say(&format!("copied {}", json(&text))),
                    Some(Err(error)) => say(&format!("error cannot copy: {error}")),
                    None => say("error no clipboard"),
                }
            }
            Line::Paste => {
                let pasted = self.clipboard().map(|clipboard| clipboard.get_text());
                match pasted {
                    Some(Ok(text)) => say(&format!("clipboard {}", json(&text))),
                    Some(Err(error)) => say(&format!("error cannot paste: {error}")),
                    None => say("error no clipboard"),
                }
            }
            Line::Quit => event_loop.exit(),
            Line::Unknown(line) => say(&format!("error unknown command {}", json(&line))),
        }
    }

    /// The clipboard, opened on first use.
    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }
}

/// `text` as a JSON string.
fn json(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

impl ApplicationHandler<Line> for App {
    /// Opens the first window.
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.context.is_some() {
            return;
        }
        self.context = Context::new(event_loop.owned_display_handle()).ok();
        self.open(event_loop, self.first_size, None);
    }

    /// A command from standard input.
    fn user_event(&mut self, event_loop: &ActiveEventLoop, line: Line) {
        self.command(event_loop, line);
    }

    /// Prints what the window received, and draws again after it so the
    /// display sees a new picture for every input.
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(open) = self.windows.get_mut(&id) else {
            return;
        };
        let number = open.number;
        let mut redraw = true;
        match event {
            WindowEvent::RedrawRequested => {
                // With --animate the next picture follows at the display's
                // pace, as an animating app's does.
                redraw = self.animate;
                open.focusing = false;
                self.draw(id);
            }
            WindowEvent::Resized(size) => {
                say(&format!("resized {number} {} {}", size.width, size.height))
            }
            WindowEvent::CursorMoved { position, .. } => {
                open.pointer = position;
                redraw = false;
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let word = match state {
                    ElementState::Pressed => "pressed",
                    ElementState::Released => "released",
                };
                let at = open.pointer;
                say(&format!(
                    "{word} {number} {} {} {}",
                    at.x.round() as i64,
                    at.y.round() as i64,
                    button_word(button)
                ));
                if state == ElementState::Pressed {
                    open.focusing = self.focus_delay;
                    if button == MouseButton::Left && std::mem::take(&mut open.drag) {
                        match open.window.drag_window() {
                            Ok(()) => say(&format!("dragging {number}")),
                            Err(error) => say(&format!("error cannot drag: {error}")),
                        }
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (f64::from(x), f64::from(y)),
                    MouseScrollDelta::PixelDelta(at) => (at.x, at.y),
                };
                say(&format!("wheel {number} {x} {y}"));
            }
            WindowEvent::KeyboardInput { event, .. } if open.focusing => {
                let _ = event;
                say(&format!("dropped {number}"));
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let word = match event.state {
                    ElementState::Pressed => "down",
                    ElementState::Released => "up",
                };
                let code = match event.physical_key {
                    PhysicalKey::Code(code) => format!("{code:?}"),
                    PhysicalKey::Unidentified(code) => format!("{code:?}"),
                };
                say(&format!("key {number} {word} {code}"));
                if event.state == ElementState::Pressed
                    && let Some(text) = &event.text
                {
                    say(&format!("text {number} {}", json(text)));
                }
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => {
                say(&format!("text {number} {}", json(&text)));
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                say(&format!(
                    "modifiers {number} {}",
                    modifier_words(modifiers.state())
                ));
            }
            WindowEvent::Focused(focused) => say(&format!("focused {number} {focused}")),
            WindowEvent::CloseRequested => {
                self.windows.remove(&id);
                say(&format!("closed {number}"));
                if self.windows.is_empty() {
                    event_loop.exit();
                }
                return;
            }
            _ => redraw = false,
        }
        if redraw && let Some(open) = self.windows.get(&id) {
            open.window.request_redraw();
        }
    }
}

/// What only some platforms have.
#[cfg(target_os = "linux")]
mod platform {
    use winit::dpi::PhysicalPosition;
    use winit::event_loop::ActiveEventLoop;
    use winit::platform::wayland::WindowAttributesExtWayland;
    use winit::platform::x11::{ActiveEventLoopExtX11, WindowAttributesExtX11, WindowType};
    use winit::window::WindowAttributes;

    /// The app id (Wayland) and class (X11) of every window.
    const APP_ID: &str = "run.devlanes.fixture";

    /// The app id on Wayland and the class on X11.
    pub(crate) fn app_id(attributes: WindowAttributes) -> WindowAttributes {
        let attributes = WindowAttributesExtWayland::with_name(attributes, APP_ID, "");
        WindowAttributesExtX11::with_name(attributes, APP_ID, APP_ID)
    }

    /// Nothing to do: winit gives the text of every key here.
    pub(crate) fn paired_text(_window: &winit::window::Window, _number: usize) {}

    /// A menu window at `at` on the X screen: an override-redirect window,
    /// which X11 apps use for menus. Wayland has no such window in winit.
    pub(crate) fn popup(
        event_loop: &ActiveEventLoop,
        attributes: WindowAttributes,
        at: PhysicalPosition<i32>,
    ) -> Option<WindowAttributes> {
        event_loop.is_x11().then(|| {
            attributes
                .with_override_redirect(true)
                .with_x11_window_type(vec![WindowType::PopupMenu])
                .with_decorations(false)
                .with_position(at)
        })
    }
}

/// What only some platforms have.
#[cfg(not(target_os = "linux"))]
mod platform {
    use winit::dpi::PhysicalPosition;
    use winit::event_loop::ActiveEventLoop;
    use winit::window::WindowAttributes;

    /// Nothing to set.
    pub(crate) fn app_id(attributes: WindowAttributes) -> WindowAttributes {
        attributes
    }

    /// On Windows, prints a text line for each character outside the Basic
    /// Multilingual Plane the window is typed, such as an emoji: typed with
    /// `SendInput`, as by the GUI host, Windows' emoji panel and Chrome
    /// Remote Desktop, it comes as two keys with half a surrogate pair each,
    /// which winit 0.30 turns into keys without text (see
    /// `devlanes_sys_windows::typed`). `--focus-delay` does not drop these;
    /// no check types one right after a click. Also prints a `wm_char` line
    /// for each `WM_CHAR` message as Windows delivered it, with its UTF-16
    /// unit and repeat count, to compare with the text winit reports.
    #[cfg(windows)]
    pub(crate) fn paired_text(window: &winit::window::Window, number: usize) {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let watched = devlanes_sys_windows::typed::on_chars(handle.hwnd.get(), move |message| {
            super::say(&format!(
                "wm_char {number} {:04x} {}",
                message.unit, message.repeat
            ));
            if let Some(c) = message.paired {
                super::say(&format!("text {number} {}", super::json(&c.to_string())));
            }
        });
        if let Err(error) = watched {
            super::say(&format!("error cannot read emoji: {error}"));
        }
    }

    /// Nothing to do elsewhere.
    #[cfg(not(windows))]
    pub(crate) fn paired_text(_window: &winit::window::Window, _number: usize) {}

    /// No popups here.
    pub(crate) fn popup(
        _event_loop: &ActiveEventLoop,
        _attributes: WindowAttributes,
        _at: PhysicalPosition<i32>,
    ) -> Option<WindowAttributes> {
        None
    }
}

/// Starts the app: `--size WIDTHxHEIGHT` and `--title TEXT` set the first
/// window, `--focus-delay` drops keys between a press and the next draw,
/// `--decorations` asks for the window manager's frame, `--animate`
/// draws continuously, for measuring a host, and `--inactive` opens windows
/// without taking the focus.
fn main() -> std::process::ExitCode {
    let mut first_size = DEFAULT_SIZE;
    let mut title = "devlanes fixture".to_owned();
    let mut focus_delay = false;
    let mut decorations = false;
    let mut animate = false;
    let mut inactive = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--focus-delay" {
            focus_delay = true;
            continue;
        }
        if arg == "--decorations" {
            decorations = true;
            continue;
        }
        if arg == "--animate" {
            animate = true;
            continue;
        }
        if arg == "--inactive" {
            inactive = true;
            continue;
        }
        match (arg.as_str(), args.next()) {
            ("--size", Some(size)) => match parse_size(&size) {
                Some(size) => first_size = size,
                None => {
                    eprintln!("devlanes-gui-fixture: --size takes WIDTHxHEIGHT");
                    return std::process::ExitCode::from(2);
                }
            },
            ("--title", Some(text)) => title = text,
            _ => {
                eprintln!(
                    "devlanes-gui-fixture: usage: devlanes-gui-fixture [--size WIDTHxHEIGHT] [--title TEXT] [--focus-delay] [--decorations] [--animate] [--inactive]"
                );
                return std::process::ExitCode::from(2);
            }
        }
    }
    let event_loop = match EventLoop::<Line>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            eprintln!("devlanes-gui-fixture: no display: {error}");
            return std::process::ExitCode::from(3);
        }
    };
    let proxy: EventLoopProxy<Line> = event_loop.create_proxy();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if proxy.send_event(parse_line(&line)).is_err() {
                return;
            }
        }
        // Standard input closed: the test is gone.
        let _ = proxy.send_event(Line::Quit);
    });
    let mut app = App {
        first_size,
        title,
        focus_delay,
        decorations,
        animate,
        inactive,
        context: None,
        windows: HashMap::new(),
        next: 1,
        clipboard: None,
    };
    match event_loop.run_app(&mut app) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("devlanes-gui-fixture: {error}");
            std::process::ExitCode::from(1)
        }
    }
}
