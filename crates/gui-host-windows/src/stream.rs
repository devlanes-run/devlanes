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

/// How long a frame request waits before the newest picture answers it.
/// Input sent before the request usually makes the app draw within a frame
/// or two, and the first picture of a capture that just started may show
/// the window before its app drew it at its current size; an app that does
/// not change sends nothing, so the last picture answers.
pub(crate) const REQUEST_WAIT: Duration = Duration::from_millis(100);

/// How long the pictures of a window that just appeared are held back at
/// least. A window is shown before its app draws into it, and
/// Windows.Graphics.Capture pictures it either way, fully transparent until
/// the app drew; viewers and screenshots would get that blank picture, and
/// the host core keeps a watched window's last picture as current.
pub(crate) const SETTLE: Duration = Duration::from_millis(150);

/// How long a new window's pictures are held back at most while they stay
/// blank: an app that never draws is shown as it is after that.
pub(crate) const SETTLE_MAX: Duration = Duration::from_secs(2);

/// While a window that just appeared holds its pictures back.
#[derive(Debug, Clone, Copy)]
struct Settling {
    /// The earliest end.
    until: Instant,
    /// The end even when nothing was drawn.
    at_most: Instant,
    /// A picture the app drew came.
    drawn: bool,
}

impl Settling {
    /// When it ends, as far as is known at the moment.
    fn end(self) -> Instant {
        if self.drawn { self.until } else { self.at_most }
    }
}

/// Whether `frame` is fully transparent, which is how a window looks before
/// its app drew into it.
fn blank(frame: &Frame) -> bool {
    (0..frame.height()).all(|y| {
        frame
            .row(y)
            .is_some_and(|row| row.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0))
    })
}

/// Pictures in a row that differ from the window's frame by the same amount
/// while the frame keeps its size, after which the capture's size counts: a
/// resize settles within one or two.
pub(crate) const MISMATCHES: u32 = 5;

/// The most pixels a side the capture may differ from the frame bounds and
/// still be taken: Windows' own differences are a border pixel or so, and a
/// larger steady one is more likely a wrong reading than the window's size.
pub(crate) const MAX_SKEW: i64 = 4;

/// How long a frame request waits for a window's first picture before it
/// is given up, so the capture started for it ends. The host core answers a
/// sync after 3 seconds whatever comes.
pub(crate) const REQUEST_GIVE_UP: Duration = Duration::from_secs(3);

/// What became of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Picture {
    /// Taken, of the window's size.
    Taken,
    /// Taken after [`MISMATCHES`] in a row, its size now the window's.
    Adopted,
    /// Dropped: of another size than the window, or the window went.
    Dropped,
    /// Dropped, the [`MISMATCHES`]th in a row off by the same amount, which
    /// is more than [`MAX_SKEW`] and so not taken.
    TooFarOff,
}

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
    /// Pictures are held back, a window that just appeared.
    settling: Option<Settling>,
    /// Pictures in a row that differ from the window's frame by
    /// `mismatch`'s amount while the frame measured its bounds.
    mismatched: u32,
    /// The difference (picture minus bounds) and the frame bounds of the
    /// mismatched pictures in a row.
    mismatch: Option<((i64, i64), Size)>,
    /// How much wider and taller the capture is than the frame bounds, once
    /// [`MISMATCHES`] showed they differ for good; back to none once a
    /// picture matches the bounds as they are.
    skew: (i64, i64),
    /// The window went; nothing more is sent for it.
    gone: bool,
    /// When the latest picture the capture delivered was composed, sent or
    /// not, on the capture's clock (`capture::clock_now`); the capture
    /// sends one only on a change.
    composed: Option<Duration>,
}

impl Stream {
    /// The state of a window announced as `info` at `now`.
    pub(crate) fn new(info: WindowInfo, now: Instant) -> Self {
        Self {
            info,
            last: None,
            resizes: Vec::new(),
            requests: Vec::new(),
            settling: Some(Settling {
                until: now + SETTLE,
                at_most: now + SETTLE_MAX,
                drawn: false,
            }),
            mismatched: 0,
            mismatch: None,
            skew: (0, 0),
            gone: false,
            composed: None,
        }
    }

    /// The description viewers have.
    pub(crate) fn info(&self) -> &WindowInfo {
        &self.info
    }

    /// When the latest picture the capture delivered was composed.
    pub(crate) fn composed(&self) -> Option<Duration> {
        self.composed
    }

    /// Whether a frame request waits for a picture.
    pub(crate) fn wants_picture(&self) -> bool {
        !self.requests.is_empty()
    }

    /// A picture arrived at `now` while the window's frame measures
    /// `bounds`. It answers the frame requests whose wait is over; younger
    /// ones wait for what the app draws next. A window that just appeared
    /// keeps it until [`SETTLE`] passed and its app drew, at most
    /// [`SETTLE_MAX`]. A picture of another size than `bounds` is from
    /// before or after a resize and is dropped, unless [`MISMATCHES`] in a
    /// row differ by the same few pixels while the frame keeps its size:
    /// then the two measure the window differently and the capture's size
    /// is taken. During a live resize the difference changes from picture
    /// to picture, so nothing is taken then.
    pub(crate) fn picture(
        &mut self,
        frame: Frame,
        bounds: Size,
        now: Instant,
        out: &mut Vec<Event>,
    ) -> Picture {
        let size = Size::new(frame.width(), frame.height());
        if self.gone {
            return Picture::Dropped;
        }
        // Before the size checks on purpose: a picture dropped below for its
        // size is still a sign the app drew, which ends a press's hold. A
        // picture that arrives late keeps the newest time.
        self.composed = self.composed.max(Some(frame.timestamp()));
        let mut taken = Picture::Taken;
        if size == bounds {
            self.skew = (0, 0);
            self.mismatched = 0;
            self.mismatch = None;
        } else if size == self.skewed(bounds) {
            self.mismatched = 0;
            self.mismatch = None;
        } else {
            let difference = (
                i64::from(size.width) - i64::from(bounds.width),
                i64::from(size.height) - i64::from(bounds.height),
            );
            if self.mismatch == Some((difference, bounds)) {
                self.mismatched += 1;
            } else {
                self.mismatch = Some((difference, bounds));
                self.mismatched = 1;
            }
            if self.mismatched < MISMATCHES {
                return Picture::Dropped;
            }
            if difference.0.abs() > MAX_SKEW || difference.1.abs() > MAX_SKEW {
                // Said once per run: a row of mismatched pictures, off by
                // one difference, between two matching ones. The pictures
                // stay dropped.
                return if self.mismatched == MISMATCHES {
                    Picture::TooFarOff
                } else {
                    Picture::Dropped
                };
            }
            // The capture and the frame bounds disagree for good, by a
            // pixel or a few: the capture's size is the picture's, and the
            // frame bounds read later are taken with the same difference.
            self.skew = difference;
            self.mismatched = 0;
            self.mismatch = None;
            taken = Picture::Adopted;
        }
        self.sized(size, out);
        if let Some(settling) = &mut self.settling {
            settling.drawn |= !blank(&frame);
            if now < settling.end() {
                self.last = Some(frame);
                return taken;
            }
            self.settling = None;
        }
        self.send(frame, now, out);
        taken
    }

    /// Sends `frame`, answering the frame requests whose wait is over, and
    /// keeps it as the last picture.
    fn send(&mut self, frame: Frame, now: Instant, out: &mut Vec<Event>) {
        let id = self.info.id;
        let send = |answers| {
            Event::Frame(CapturedFrame {
                window: id,
                frame: frame.clone(),
                damage: Vec::new(),
                answers,
            })
        };
        let (due, waiting): (Vec<_>, Vec<_>) = self
            .requests
            .drain(..)
            .partition(|(_, deadline)| *deadline <= now);
        self.requests = waiting;
        if due.is_empty() {
            out.push(send(None));
        }
        out.extend(due.into_iter().map(|(request, _)| send(Some(request))));
        self.last = Some(frame);
    }

    /// The window's frame measures `size` now, as the desktop thread read it.
    pub(crate) fn bounds(&mut self, size: Size, out: &mut Vec<Event>) {
        let size = self.skewed(size);
        if !self.gone && size.is_nonzero() {
            self.sized(size, out);
        }
    }

    /// The frame size that makes the capture's picture `picture` big.
    pub(crate) fn frame_for(&self, picture: Size) -> Size {
        let side = |side: u32, skew: i64| {
            u32::try_from((i64::from(side) - skew).max(1)).unwrap_or(u32::MAX)
        };
        Size::new(
            side(picture.width, self.skew.0),
            side(picture.height, self.skew.1),
        )
    }

    /// The size the capture gives a window whose frame measures `bounds`.
    fn skewed(&self, bounds: Size) -> Size {
        let side = |side: u32, skew: i64| {
            u32::try_from((i64::from(side) + skew).max(0)).unwrap_or(u32::MAX)
        };
        Size::new(
            side(bounds.width, self.skew.0),
            side(bounds.height, self.skew.1),
        )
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

    /// A viewer asked for a frame at `now`: the newest picture answers it
    /// once [`REQUEST_WAIT`] passed, or the first one after that.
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
        match self.settling {
            Some(settling) if now < settling.end() => return,
            Some(_) => {
                self.settling = None;
                if let Some(last) = self.last.clone() {
                    self.send(last, now, out);
                }
            }
            None => {}
        }
        let Some(last) = self.last.clone() else {
            // No picture to answer with: requests that waited long enough
            // are given up, so the capture started for them can end.
            self.requests
                .retain(|(_, due)| now < *due + REQUEST_GIVE_UP);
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
        let settled = self.settling.map(Settling::end);
        let requests = match self.last {
            Some(_) => self
                .requests
                .iter()
                .map(|(_, at)| (*at).max(settled.unwrap_or(*at)))
                .min(),
            None => self
                .requests
                .iter()
                .map(|(_, at)| *at + REQUEST_GIVE_UP)
                .min(),
        };
        self.resizes
            .iter()
            .map(|(_, at)| *at)
            .chain(requests)
            .chain(settled)
            .min()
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

    /// A window of 400x300 announced to viewers at `at`.
    fn stream_at(at: Instant) -> Stream {
        Stream::new(
            WindowInfo {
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
            },
            at,
        )
    }

    /// A window that appeared [`SETTLE`] before `now`, so its pictures go out.
    fn stream(now: Instant) -> Stream {
        stream_at(now - SETTLE)
    }

    /// A window that just appeared sends no picture until it settled, then
    /// the newest one, which also answers a request made meanwhile: the
    /// first picture of a new window shows it before its app drew.
    #[test]
    fn a_new_window_sends_its_newest_picture_once_settled() {
        let start = Instant::now();
        let mut stream = stream_at(start);
        let mut out = Vec::new();
        let blank = Frame::packed(400, 300, vec![0; 400 * 300 * 4]).expect("a picture");
        stream.picture(blank, Size::new(400, 300), start, &mut out);
        stream.request(1, start);
        stream.picture(
            picture(400, 300),
            Size::new(400, 300),
            start + REQUEST_WAIT,
            &mut out,
        );
        stream.expire(start + REQUEST_WAIT, &mut out);
        assert!(out.is_empty(), "{:?}", words(&out));
        assert_eq!(stream.deadline(), Some(start + SETTLE));
        stream.expire(start + SETTLE, &mut out);
        assert_eq!(words(&out), ["frame 400x300 Some(1)"]);
        let Event::Frame(sent) = &out[0] else {
            unreachable!()
        };
        assert_eq!(
            sent.frame.data()[0],
            0xff,
            "the app's picture, not the blank one"
        );

        // An app that has not drawn keeps its window blank: held back
        // longer, then shown as it is.
        let mut slow = stream_at(start);
        let mut out = Vec::new();
        let blank = Frame::packed(400, 300, vec![0; 400 * 300 * 4]).expect("a picture");
        slow.picture(blank, Size::new(400, 300), start, &mut out);
        slow.expire(start + SETTLE, &mut out);
        assert!(out.is_empty(), "{:?}", words(&out));
        slow.expire(start + SETTLE_MAX, &mut out);
        assert_eq!(words(&out), ["frame 400x300 None"]);
    }

    /// A resize is answered once, after the size change and before the
    /// first picture of the new size; pictures of the old size that are
    /// still in flight are dropped, and the window's own later change of
    /// size is answered with no request.
    #[test]
    fn a_resize_is_answered_once_before_pictures_of_its_size() {
        let now = Instant::now();
        let mut stream = stream(now);
        let mut out = Vec::new();
        assert!(stream.resize(7, Size::new(200, 100), now, &mut out));
        // Still the old size on screen, then the new one.
        stream.picture(picture(400, 300), Size::new(200, 100), now, &mut out);
        stream.bounds(Size::new(200, 100), &mut out);
        stream.picture(picture(400, 300), Size::new(200, 100), now, &mut out);
        stream.picture(picture(200, 100), Size::new(200, 100), now, &mut out);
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
        let mut stream = stream(now);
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

    /// Pictures that keep another size than the frame bounds by the same
    /// pixel are taken after a few in a row, and the frame bounds read later
    /// are taken with that difference, so the size does not flip back; a
    /// picture of the bounds' own size undoes it. A live resize, where the
    /// difference changes with every picture, and a steady difference of
    /// more than a few pixels are never taken. A frame request for a window
    /// with no picture is given up, so its capture can end.
    #[test]
    fn stuck_pictures_and_requests_come_loose() {
        use Picture::{Adopted, Dropped, Taken, TooFarOff};
        let n = MISMATCHES as usize;
        let steady =
            |picture: (u32, u32), bounds: (u32, u32), count: usize| vec![(picture, bounds); count];
        // A person drags the window's edge: each picture is a few pixels
        // behind the frame read after it.
        let dragged: Vec<_> = (0..12u32)
            .map(|i| ((400 + i * 7, 300), (405 + i * 7, 300)))
            .collect();
        let back = [
            steady((401, 300), (400, 300), n),
            steady((400, 300), (400, 300), 1),
        ]
        .concat();
        // Pictures with the frame bounds read for each, what became of
        // them, and the window's size after the bounds are read again.
        type Case = (&'static str, Vec<(Wh, Wh)>, Vec<Picture>, Wh);
        type Wh = (u32, u32);
        let cases: [Case; 4] = [
            (
                "a steady pixel",
                steady((401, 300), (400, 300), n),
                [vec![Dropped; n - 1], vec![Adopted]].concat(),
                (401, 300),
            ),
            ("a live resize", dragged, vec![Dropped; 12], (400, 300)),
            (
                "matching again",
                back,
                [vec![Dropped; n - 1], vec![Adopted, Taken]].concat(),
                (400, 300),
            ),
            (
                "too far off",
                steady((420, 300), (400, 300), n + 2),
                [vec![Dropped; n - 1], vec![TooFarOff, Dropped, Dropped]].concat(),
                (400, 300),
            ),
        ];
        let now = Instant::now();
        for (name, pictures, expected, size) in cases {
            let mut stream = stream(now);
            let mut out = Vec::new();
            let got: Vec<Picture> = pictures
                .iter()
                .map(|&((w, h), (bw, bh))| {
                    stream.picture(picture(w, h), Size::new(bw, bh), now, &mut out)
                })
                .collect();
            assert_eq!(got, expected, "{name}");
            stream.bounds(Size::new(400, 300), &mut out);
            assert_eq!(stream.info().size, Size::new(size.0, size.1), "{name}");
        }

        let mut skewed = stream(now);
        for _ in 0..MISMATCHES {
            skewed.picture(picture(401, 300), Size::new(400, 300), now, &mut Vec::new());
        }
        assert_eq!(skewed.frame_for(Size::new(301, 200)), Size::new(300, 200));

        let mut empty = stream_at(now);
        empty.request(1, now);
        assert!(empty.wants_picture());
        empty.expire(now + REQUEST_WAIT + REQUEST_GIVE_UP, &mut Vec::new());
        assert!(!empty.wants_picture());
    }

    /// A frame request is answered by the newest picture once its wait is
    /// over, not by the first picture of a capture that just started (the
    /// app may not have drawn yet); with no picture at all it waits for the
    /// first, and a window that does not change answers from its last.
    #[test]
    fn frame_requests_are_answered_by_the_newest_picture() {
        let now = Instant::now();
        let mut stream = stream(now);
        let mut out = Vec::new();
        stream.request(1, now);
        stream.expire(now + REQUEST_WAIT, &mut out);
        assert!(out.is_empty(), "no picture yet: {:?}", words(&out));
        stream.request(2, now + REQUEST_WAIT);
        // A blank first picture, then the app's own; request 1 waited long
        // enough for the first, request 2 gets the newest at its deadline.
        stream.picture(
            picture(400, 300),
            Size::new(400, 300),
            now + REQUEST_WAIT,
            &mut out,
        );
        stream.picture(
            picture(400, 300),
            Size::new(400, 300),
            now + REQUEST_WAIT,
            &mut out,
        );
        assert_eq!(stream.deadline(), Some(now + REQUEST_WAIT * 2));
        stream.expire(now + REQUEST_WAIT * 2, &mut out);
        assert_eq!(
            words(&out),
            [
                "frame 400x300 Some(1)",
                "frame 400x300 None",
                "frame 400x300 Some(2)"
            ]
        );
    }
}
