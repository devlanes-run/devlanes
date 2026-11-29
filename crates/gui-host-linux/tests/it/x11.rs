//! An X11 client of the test's own, for the X clipboard: it reads the
//! `CLIPBOARD` selection as any X app does, owns it with text of its own,
//! and says what the X server answered at each step, so a failure shows
//! where the bridge stops.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
    SelectionRequestEvent, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

/// What one read of the clipboard saw.
#[derive(Debug)]
pub struct Read {
    /// The window that owns `CLIPBOARD`, 0 for none.
    pub owner: Window,
    /// The targets the owner offers, by name, or why there are none.
    pub targets: Result<Vec<String>, String>,
    /// The text for each target asked for, or why there is none.
    pub texts: Vec<(String, Result<String, String>)>,
}

impl Read {
    /// The UTF-8 text, when the owner gave it.
    pub fn utf8(&self) -> Option<&str> {
        self.texts
            .iter()
            .find(|(target, _)| target == "UTF8_STRING")
            .and_then(|(_, text)| text.as_deref().ok())
    }
}

/// A connection to an X display with a window of its own.
pub struct X11Client {
    conn: RustConnection,
    window: Window,
}

impl X11Client {
    /// Connects to `display` (such as `:0`).
    pub fn connect(display: &str) -> Self {
        let (conn, screen) = x11rb::connect(Some(display)).expect("connects to the X server");
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id().expect("an id");
        conn.create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .expect("creates a window");
        conn.flush().expect("flushes");
        Self { conn, window }
    }

    /// The atom named `name`.
    fn atom(&self, name: &str) -> Atom {
        self.conn
            .intern_atom(false, name.as_bytes())
            .expect("interns")
            .reply()
            .expect("an atom")
            .atom
    }

    /// The name of `atom`.
    fn name(&self, atom: Atom) -> String {
        self.conn
            .get_atom_name(atom)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
            .unwrap_or_else(|| format!("atom {atom}"))
    }

    /// Asks the owner of `CLIPBOARD` to convert it to `target` and waits up
    /// to two seconds for the answer: the property's bytes and type.
    fn convert(&self, target: Atom) -> Result<(Atom, Vec<u8>), String> {
        let clipboard = self.atom("CLIPBOARD");
        let property = self.atom("ACME_CLIPBOARD");
        self.conn
            .convert_selection(self.window, clipboard, target, property, CURRENT_TIME)
            .map_err(|error| error.to_string())?;
        self.conn.flush().map_err(|error| error.to_string())?;
        let end = Instant::now() + Duration::from_secs(2);
        let notify: SelectionNotifyEvent = loop {
            match self
                .conn
                .poll_for_event()
                .map_err(|error| error.to_string())?
            {
                Some(Event::SelectionNotify(event)) => break event,
                Some(_) => {}
                None if Instant::now() > end => return Err("no SelectionNotify in 2 s".into()),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        if notify.property == NONE {
            return Err("the owner refused (property None)".into());
        }
        let reply = self
            .conn
            .get_property(true, self.window, property, AtomEnum::ANY, 0, u32::MAX / 4)
            .map_err(|error| error.to_string())?
            .reply()
            .map_err(|error| error.to_string())?;
        Ok((reply.type_, reply.value))
    }

    /// Reads the clipboard: its owner, its targets, and the text for
    /// `UTF8_STRING`, `text/plain;charset=utf-8` and `STRING`.
    pub fn read(&self) -> Read {
        let clipboard = self.atom("CLIPBOARD");
        let owner = self
            .conn
            .get_selection_owner(clipboard)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map_or(NONE, |reply| reply.owner);
        let mut read = Read {
            owner,
            targets: Err("nobody owns CLIPBOARD".into()),
            texts: Vec::new(),
        };
        if owner == NONE {
            return read;
        }
        read.targets = self.convert(self.atom("TARGETS")).map(|(_, bytes)| {
            let (atoms, _) = bytes.as_chunks::<4>();
            atoms
                .iter()
                .map(|atom| self.name(u32::from_ne_bytes(*atom)))
                .collect()
        });
        for target in ["UTF8_STRING", "text/plain;charset=utf-8", "STRING"] {
            let text = self
                .convert(self.atom(target))
                .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned());
            read.texts.push((target.to_owned(), text));
        }
        read
    }

    /// Owns `CLIPBOARD` with `text` and serves requests for `TARGETS` and
    /// `UTF8_STRING` until `until` passes.
    pub fn own(self, text: &str, until: Instant) {
        let clipboard = self.atom("CLIPBOARD");
        let targets = self.atom("TARGETS");
        let utf8 = self.atom("UTF8_STRING");
        self.conn
            .set_selection_owner(self.window, clipboard, CURRENT_TIME)
            .expect("takes the clipboard");
        self.conn.flush().expect("flushes");
        while Instant::now() < until {
            let event = match self.conn.poll_for_event() {
                Ok(Some(event)) => event,
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(_) => return,
            };
            let Event::SelectionRequest(request) = event else {
                continue;
            };
            let answered = self.answer(&request, targets, utf8, text);
            let notify = SelectionNotifyEvent {
                response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: request.time,
                requestor: request.requestor,
                selection: request.selection,
                target: request.target,
                property: if answered { request.property } else { NONE },
            };
            let _ = self
                .conn
                .send_event(false, request.requestor, EventMask::NO_EVENT, notify);
            let _ = self.conn.flush();
        }
    }

    /// Writes the answer to `request` into its property; false for a target
    /// it does not serve.
    fn answer(
        &self,
        request: &SelectionRequestEvent,
        targets: Atom,
        utf8: Atom,
        text: &str,
    ) -> bool {
        if request.target == targets {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    request.property,
                    AtomEnum::ATOM,
                    &[targets, utf8],
                )
                .is_ok()
        } else if request.target == utf8 {
            self.conn
                .change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    request.property,
                    utf8,
                    text.as_bytes(),
                )
                .is_ok()
        } else {
            false
        }
    }
}
