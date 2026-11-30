//! One window's description, its last picture and the answers it owes,
//! shared by the desktop thread and the capture's delivery threads.
//!
//! The size viewers see changes in one place, whichever thread notices it
//! first: the capture with a picture of the new size, or the desktop thread
//! when the window moved or was resized. Every size change goes out as a
//! `WindowChanged`, then the `Resized` answers it owes, before any picture
//! of that size. A picture whose size differs from the window's frame at
//! the moment it arrives is from before a resize, or ahead of it, and is
//! dropped: windows that change their size never flip back and forth.

use std::time::{Duration, Instant};

use devlanes_gui_codec::Frame;
use devlanes_gui_host::{CapturedFrame, Event};
use devlanes_gui_proto::{Size, WindowInfo};

/// How long a resize may take before it is answered anyway: an app that
/// ignores the request, keeps its size or is hung shows no change.
pub(crate) const RESIZE_WAIT: Duration = Duration::from_secs(1);

/// How long a frame request waits for a new picture before the last one
/// answers it. Input sent before the request usually makes the app draw
/// within a frame or two; an app that does not change sends nothing.
pub(crate) const REQUEST_WAIT: Duration = Duration::from_millis(100);

/// What one window's thread-shared state holds.
#[derive(Debug)]
pub(crate) struct Stream {
    /// The description viewers have.
    info: WindowInfo,
    /// The last picture, sent again to answer a frame request.
    last: Option<Frame>,
    /// Resizes not answered yet, with their deadlines.
    resizes: Vec<(u64, Instant)>,
    /// Frame requests not answered yet, with the time the last picture may
    /// answer them.
    requests: Vec<(u64, Instant)>,
    /// The window went; nothing more is sent for it.
    gone: bool,
}

impl Stream {
    /// The state of a window just announced as `info`.
    pub(crate) fn new(info: WindowInfo) -> Self {
        Self {
            info,
            last: None,
            resizes: Vec::new(),
            requests: Vec::new(),
            gone: false,
        }
    }

    /// The description viewers have.
    pub(crate) fn info(&self) -> &WindowInfo {
        &self.info
    }

    /// Whether a frame request waits for a picture.
    pub(crate) fn wants_picture(&self) -> bool {
        !self.requests.is_empty()
    }

    /// A picture arrived while the window's frame measures `bounds`.
    pub(crate) fn picture(&mut self, frame: Frame, bounds: Size, out: &mut Vec<Event>) {
        let size = Size::new(frame.width(), frame.height());
        if self.gone || size != bounds {
            return;
        }
        self.sized(size, out);
        let id = self.info.id;
        let send = |answers| {
            Event::Frame(CapturedFrame {
                window: id,
                frame: frame.clone(),
                damage: Vec::new(),
                answers,
            })
        };
        if self.requests.is_empty() {
            out.push(send(None));
        }
        out.extend(
            self.requests
                .drain(..)
                .map(|(request, _)| send(Some(request))),
        );
        self.last = Some(frame);
    }

    /// The window's frame measures `size` now, as the desktop thread read it.
    pub(crate) fn bounds(&mut self, size: Size, out: &mut Vec<Event>) {
        if !self.gone && size.is_nonzero() {
            self.sized(size, out);
        }
    }

    /// The description changed in something other than the size.
    pub(crate) fn describe(&mut self, info: WindowInfo, out: &mut Vec<Event>) {
        let info = WindowInfo {
            size: self.info.size,
            ..info
        };
        if !self.gone && info != self.info {
            self.info = info;
            out.push(Event::WindowChanged(self.info.clone()));
        }
    }

    /// Takes `size` as the window's size when it is new, with the change
    /// and the answers it settles.
    fn sized(&mut self, size: Size, out: &mut Vec<Event>) {
        if size == self.info.size {
            return;
        }
        self.info.size = size;
        out.push(Event::WindowChanged(self.info.clone()));
        let id = self.info.id;
        if self.resizes.is_empty() {
            out.push(Event::Resized {
                window: id,
                answers: None,
            });
        }
        out.extend(self.resizes.drain(..).map(|(request, _)| Event::Resized {
            window: id,
            answers: Some(request),
        }));
    }

    /// A viewer asked for `wanted` at `now`. Returns whether the window has
    /// to be resized; when it already has that size the answer goes at once.
    pub(crate) fn resize(
        &mut self,
        request: u64,
        wanted: Size,
        now: Instant,
        out: &mut Vec<Event>,
    ) -> bool {
        if wanted == self.info.size {
            out.push(Event::Resized {
                window: self.info.id,
                answers: Some(request),
            });
            return false;
        }
        self.resizes.push((request, now + RESIZE_WAIT));
        true
    }

    /// Answers resize `request` at once, as for a window that cannot change
    /// its size now (minimized).
    pub(crate) fn refuse_resize(&self, request: u64, out: &mut Vec<Event>) {
        out.push(Event::Resized {
            window: self.info.id,
            answers: Some(request),
        });
    }

    /// A viewer asked for a frame at `now`: the next picture answers it, or
    /// the last one once [`REQUEST_WAIT`] passed.
    pub(crate) fn request(&mut self, request: u64, now: Instant) {
        self.requests.push((request, now + REQUEST_WAIT));
    }

    /// Answers what is due at `now`: resizes that saw no change, and frame
    /// requests with the last picture when there is one (without one, the
    /// first picture still answers them).
    pub(crate) fn expire(&mut self, now: Instant, out: &mut Vec<Event>) {
        let id = self.info.id;
        let (due, waiting): (Vec<_>, Vec<_>) = self
            .resizes
            .drain(..)
            .partition(|(_, deadline)| *deadline <= now);
        self.resizes = waiting;
        out.extend(due.into_iter().map(|(request, _)| Event::Resized {
            window: id,
            answers: Some(request),
        }));
        let Some(last) = self.last.clone() else {
            return;
        };
        let (due, waiting): (Vec<_>, Vec<_>) = self
            .requests
            .drain(..)
            .partition(|(_, deadline)| *deadline <= now);
        self.requests = waiting;
        out.extend(due.into_iter().map(|(request, _)| {
            Event::Frame(CapturedFrame {
                window: id,
                frame: last.clone(),
                damage: Vec::new(),
                answers: Some(request),
            })
        }));
    }

    /// The next time [`Stream::expire`] has something to do.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let requests = self
            .last
            .as_ref()
            .and_then(|_| self.requests.iter().map(|(_, at)| *at).min());
        self.resizes.iter().map(|(_, at)| *at).chain(requests).min()
    }

    /// The window went: the resizes it owes are answered, then it is removed.
    pub(crate) fn close(&mut self, out: &mut Vec<Event>) {
        if self.gone {
            return;
        }
        self.gone = true;
        let id = self.info.id;
        out.extend(self.resizes.drain(..).map(|(request, _)| Event::Resized {
            window: id,
            answers: Some(request),
        }));
        self.requests.clear();
        out.push(Event::WindowRemoved(id));
    }
}

#[cfg(test)]
mod tests {
    use devlanes_gui_proto::WindowId;

    use super::*;

    /// A plain picture of `width` by `height`.
    fn picture(width: u32, height: u32) -> Frame {
        Frame::packed(width, height, vec![0xff; (width * height * 4) as usize]).expect("a picture")
    }

    /// The events in words a failure can show.
    fn words(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                Event::WindowChanged(info) => format!("changed {:?}", info.size),
                Event::Resized { answers, .. } => format!("resized {answers:?}"),
                Event::Frame(frame) => format!(
                    "frame {}x{} {:?}",
                    frame.frame.width(),
                    frame.frame.height(),
                    frame.answers
                ),
                Event::WindowRemoved(_) => "removed".to_owned(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    /// A window of 400x300 announced to viewers.
    fn stream() -> Stream {
        Stream::new(WindowInfo {
            id: WindowId(1),
            title: "acme".into(),
            app_id: String::new(),
            size: Size::new(400, 300),
            min_size: None,
            max_size: None,
            draws_own_frame: true,
            reports_moves: false,
            parent: None,
            offset: devlanes_gui_proto::Point::default(),
            lock: devlanes_gui_proto::LockState::Unlocked,
            kind: devlanes_gui_proto::WindowKind::Toplevel,
        })
    }

    /// A resize is answered once, after the size change and before the
    /// first picture of the new size; pictures of the old size that are
    /// still in flight are dropped, and the window's own later change of
    /// size is answered with no request.
    #[test]
    fn a_resize_is_answered_once_before_pictures_of_its_size() {
        let now = Instant::now();
        let mut stream = stream();
        let mut out = Vec::new();
        assert!(stream.resize(7, Size::new(200, 100), now, &mut out));
        // Still the old size on screen, then the new one.
        stream.picture(picture(400, 300), Size::new(200, 100), &mut out);
        stream.bounds(Size::new(200, 100), &mut out);
        stream.picture(picture(400, 300), Size::new(200, 100), &mut out);
        stream.picture(picture(200, 100), Size::new(200, 100), &mut out);
        stream.expire(now + RESIZE_WAIT * 2, &mut out);
        stream.bounds(Size::new(220, 100), &mut out);
        assert_eq!(
            words(&out),
            [
                "changed Size { width: 200, height: 100 }",
                "resized Some(7)",
                "frame 200x100 None",
                "changed Size { width: 220, height: 100 }",
                "resized None",
            ]
        );
    }

    /// A resize that changes nothing is answered at its deadline, and one
    /// to the current size at once; a closing window answers what it owes
    /// before it goes.
    #[test]
    fn resizes_without_a_change_are_answered_anyway() {
        let now = Instant::now();
        let mut stream = stream();
        let mut out = Vec::new();
        assert!(!stream.resize(1, Size::new(400, 300), now, &mut out));
        assert!(stream.resize(2, Size::new(10, 10), now, &mut out));
        assert!(stream.resize(3, Size::new(20, 20), now + RESIZE_WAIT / 2, &mut out));
        stream.expire(now + RESIZE_WAIT, &mut out);
        stream.close(&mut out);
        assert_eq!(
            words(&out),
            [
                "resized Some(1)",
                "resized Some(2)",
                "resized Some(3)",
                "removed"
            ]
        );
    }

    /// A window that does not change sends one picture; a frame request is
    /// answered by the next picture, or by the cached one once its wait is
    /// over, and waits for the first picture when there is none yet.
    #[test]
    fn frame_requests_are_answered_from_the_last_picture() {
        let now = Instant::now();
        let mut stream = stream();
        let mut out = Vec::new();
        stream.request(1, now);
        stream.expire(now + REQUEST_WAIT, &mut out);
        assert!(out.is_empty(), "no picture yet: {:?}", words(&out));
        stream.picture(picture(400, 300), Size::new(400, 300), &mut out);
        stream.request(2, now);
        assert_eq!(stream.deadline(), Some(now + REQUEST_WAIT));
        stream.expire(now + REQUEST_WAIT, &mut out);
        assert_eq!(
            words(&out),
            ["frame 400x300 Some(1)", "frame 400x300 Some(2)"]
        );
    }
}
