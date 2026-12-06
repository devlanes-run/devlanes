//! The boxes view's modals on screen: the new connection form, the attached
//! `connect` with its questions and outcome, and the pairing code for
//! another machine. Each returns the dialog's title, body and keys for
//! [`super::dialog::render`] to fit and frame.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::dialog::{choice_row, keys};
use super::fit;
use crate::app::{App, SPONSOR_CHOICES, SPONSOR_NOTICE_KEY};
use crate::connect::{
    ConnectDialog, Field, NoP2pCode, Offer, PairDialog, PairState, PairedClient, Prompt, Reach,
    Short, Step, countdown, p2p_code_shown, row_shown,
};
use crate::text::{self, clean};
use crate::theme::{Glyph, Glyphs, Theme, Tone};

/// What a dialog shows: its title, its body and its keys.
type Parts = (String, Vec<Line<'static>>, Vec<Line<'static>>);

/// The label column of the form's rows: the marker, a space and the label.
const LABEL: usize = 12;

/// `text` wrapped in `width` cells, in `style`.
fn wrapped(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    text::wrap(&clean(text), width.max(1))
        .into_iter()
        .map(|line| Line::styled(line, style))
        .collect()
}

/// The typing cursor.
fn cursor(theme: &Theme) -> &'static str {
    if theme.glyphs == Glyphs::Ascii {
        "_"
    } else {
        "▏"
    }
}

/// `▌ Name       ` or `  Name       `: the marker and the label of a form
/// row, as the options page starts its rows.
fn label_spans(theme: &Theme, label: &str, focused: bool) -> Vec<Span<'static>> {
    let marker = if focused {
        theme.glyph(Glyph::Marker)
    } else {
        " "
    };
    vec![
        Span::styled(marker, theme.focus()),
        Span::raw(format!(" {label:<w$}", w = LABEL - 2)),
    ]
}

/// What a placeholder looks like: dimmer than typed text, and slanted where
/// the terminal can, so it never reads as a value.
fn placeholder_style(theme: &Theme) -> Style {
    theme.quiet().add_modifier(Modifier::ITALIC)
}

/// `▌ Name        hetzner▏      `: a text row of a form, padded to `width`
/// so the dialog keeps its width as the text grows. While it has the keys
/// the row is selected as the options page selects one, and its field is
/// cut out of the selection like the value being edited there. A value too
/// long for the field shows its end; an empty one shows `placeholder`.
fn input_row(
    theme: &Theme,
    label: &str,
    value: &str,
    placeholder: &str,
    focused: bool,
    width: usize,
) -> Line<'static> {
    let mut spans = label_spans(theme, label, focused);
    // A space each side of the text inside the field.
    let room = width.saturating_sub(LABEL + 2).max(2);
    let field = if focused {
        crate::settings::editing_style(theme)
    } else {
        Style::new()
    };
    let mut cells = vec![Span::styled(" ", field)];
    let chars: Vec<char> = value.chars().collect();
    if chars.is_empty() {
        if focused {
            cells.push(Span::styled(cursor(theme), field));
        }
        let hint = text::clip(placeholder, room.saturating_sub(1));
        let style = if focused {
            field
                .remove_modifier(Modifier::BOLD)
                .patch(placeholder_style(theme))
        } else {
            placeholder_style(theme)
        };
        cells.push(Span::styled(hint, style));
    } else {
        // The end of the text stays in view while typing.
        let room = room.saturating_sub(usize::from(focused));
        let shown: String = if chars.len() > room {
            let tail: String = chars[chars.len() - (room - 1)..].iter().collect();
            format!("…{tail}")
        } else {
            value.to_owned()
        };
        cells.push(Span::styled(shown, field));
        if focused {
            cells.push(Span::styled(cursor(theme), field));
        }
    }
    if !focused {
        spans.extend(cells);
        return pad(spans, width);
    }
    let used = super::spans_width(&cells);
    cells.push(Span::styled(
        " ".repeat(width.saturating_sub(LABEL + used)),
        field,
    ));
    let mut spans = selected(theme, spans);
    spans.extend(cells);
    fit(spans, width)
}

/// `▌ Reach      ◂ peer to peer ▸`: how the box is reached, one value that
/// left and right change, as the options page draws a value. While the row
/// has the keys it is selected whole and the value is the edited chip;
/// otherwise the value reads like a typed one.
fn reach_row(theme: &Theme, reach: Reach, focused: bool, width: usize) -> Line<'static> {
    let value = match reach {
        Reach::P2p => "peer to peer",
        Reach::Ssh => "over SSH",
        Reach::Command => "through a command",
    };
    let spans = label_spans(theme, "Reach", focused);
    if !focused {
        let mut spans = spans;
        spans.push(Span::raw(format!(" {value}")));
        return pad(spans, width);
    }
    let (less, more) = if theme.glyphs == Glyphs::Ascii {
        ("<", ">")
    } else {
        ("◂", "▸")
    };
    let mut spans = selected(theme, spans);
    spans.push(Span::styled(
        format!("{less} {value} {more}"),
        crate::settings::editing_style(theme),
    ));
    let used = super::spans_width(&spans);
    spans.push(Span::styled(
        " ".repeat(width.saturating_sub(used)),
        theme.selection(),
    ));
    fit(spans, width)
}

/// `spans` in the selection's colors, as a selected row of the options page.
fn selected(theme: &Theme, spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    spans
        .into_iter()
        .map(|span| span.patch_style(theme.selection()))
        .collect()
}

/// `text`'s first sentence and what follows it, each ending in a period:
/// `hetzner does not accept connections. Set … there` gives
/// `hetzner does not accept connections.` and `Set … there.`.
fn sentences(text: &str) -> (String, Option<String>) {
    let stop = |part: &str| {
        let part = part.trim();
        if part.ends_with(['.', '?', '!']) {
            part.to_owned()
        } else {
            format!("{part}.")
        }
    };
    // A sentence starts with a capital, so the ". " inside a path such as
    // `/home/j. doe` does not end one.
    let end = text
        .match_indices(". ")
        .map(|(at, _)| at)
        .find(|at| text[at + 2..].starts_with(|c: char| c.is_uppercase()));
    match end {
        Some(at) => (stop(&text[..at]), Some(stop(&text[at + 2..]))),
        None => (stop(text), None),
    }
}

/// `spans` cut to `width` cells, then filled with spaces to it.
fn pad(spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let mut line = fit(spans, width);
    let used = line.width();
    if used < width {
        line.spans.push(Span::raw(" ".repeat(width - used)));
    }
    line
}

/// The connect modal's parts for its step.
pub(super) fn connect(app: &App, dialog: &ConnectDialog, width: usize) -> Parts {
    let theme = &app.theme;
    let host = clean(&dialog.host);
    let title = if host.is_empty() {
        "pair with a box".to_owned()
    } else {
        format!("connect {host}")
    };
    match &dialog.step {
        Step::Form => form(theme, dialog, width),
        Step::Saving => {
            let body = vec![Line::from(vec![
                Span::styled(
                    format!("{} ", theme.spinner(app.spin)),
                    theme.tone(Tone::Busy),
                ),
                Span::raw(format!("saving remote.boxes.{host}.command…")),
            ])];
            // It takes a moment and then connects, so no key stops it.
            (format!("connect {host}"), body, Vec::new())
        }
        Step::Waiting => waiting(app, dialog, width),
        Step::Prompt(prompt) => question(theme, &host, prompt, width),
        Step::Failed(worded) => {
            // The first sentence says what happened; what to do follows plain.
            let (head, rest) = sentences(&worded.summary);
            let mut body = wrapped(
                &head,
                width,
                theme.tone(Tone::Failure).add_modifier(Modifier::BOLD),
            );
            if let Some(rest) = rest {
                body.extend(wrapped(&rest, width, Style::new()));
            }
            for detail in &worded.detail {
                body.extend(wrapped(detail, width, Style::new()));
            }
            if let Some(hint) = &worded.hint {
                body.extend(wrapped(&format!("run: {hint}"), width, theme.quiet()));
            }
            // The pairing went through before the link failed: the pairing
            // code is spent and the box is kept, so no new code is needed.
            if let Some(paired) = &dialog.paired {
                body.extend(wrapped(&paired.words(), width, Style::new()));
            }
            // A pairing code is not kept once sent, so trying again means
            // pasting it.
            let again = if dialog.pastes_again() {
                "paste again"
            } else {
                "try again"
            };
            let tail = vec![keys(theme, &[("enter", again), ("esc", "close")])];
            (title, body, tail)
        }
        Step::Connected => {
            let name = dialog
                .paired
                .as_ref()
                .map_or(host, |paired| clean(&paired.name));
            let bold = Style::new().add_modifier(Modifier::BOLD);
            let mut body = wrapped(&format!("Connected to {name}"), width, bold);
            body.extend(sponsor_lines(theme, width));
            let tail = sponsor_tail(theme, dialog.sponsor_choice, width);
            ("connected".to_owned(), body, tail)
        }
    }
}

/// The sponsor notice, under the line a dialog after a pairing peer to
/// peer starts with: its text, then `Sponsor` in pink and `star` in yellow
/// before the address, written out for a machine without a browser.
fn sponsor_lines(theme: &Theme, width: usize) -> Vec<Line<'static>> {
    use devlanes_cli::sponsor::{ASK, SPONSOR_WORD, STAR_WORD, human, shown_url};
    let mut lines = vec![Line::from("")];
    lines.extend(wrapped(&human(), width, Style::new()));
    lines.push(Line::from(""));
    // `Sponsor` starts the line and `star` ends it before the colon.
    let middle = ASK
        .strip_prefix(SPONSOR_WORD)
        .and_then(|rest| rest.strip_suffix(&format!("{STAR_WORD}:")))
        .unwrap_or_default();
    lines.push(Line::from(vec![
        Span::styled(SPONSOR_WORD, theme.pink()),
        Span::raw(middle),
        Span::styled(STAR_WORD, theme.star()),
        Span::raw(":"),
    ]));
    lines.push(Line::raw(shown_url()));
    lines
}

/// The sponsor notice's tail: the choices with `choice` selected, a blank
/// line and the keys. In the tail, which a short terminal keeps whole, a
/// row the keys act on is always drawn.
fn sponsor_tail(theme: &Theme, choice: usize, width: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = SPONSOR_CHOICES
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let mut label = vec![Span::raw(format!("{label} "))];
            // The key it sets, dim as the quit dialog's `(tui.on_quit)`.
            if index == 1 {
                label.push(Span::styled(
                    format!("({SPONSOR_NOTICE_KEY})"),
                    theme.quiet(),
                ));
            }
            choice_row(theme, label, index == choice, width)
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(sponsor_keys(theme));
    lines
}

/// `s star   d donate   ↑↓ select   enter choose`, as [`keys`] draws a key
/// row, with `star` in yellow and `donate` in pink like the words of the
/// notice.
fn sponsor_keys(theme: &Theme) -> Line<'static> {
    let mut line = keys(
        theme,
        &[
            ("s", "star"),
            ("d", "donate"),
            ("↑↓", "select"),
            ("enter", "choose"),
        ],
    );
    for span in &mut line.spans {
        match span.content.as_ref() {
            " star" => span.style = theme.star(),
            " donate" => span.style = theme.pink(),
            _ => {}
        }
    }
    line
}

/// Whether `dialog` shows the sponsor notice, whose border is pink.
pub(super) fn shows_sponsor(app: &App, dialog: &crate::app::Dialog) -> bool {
    match dialog {
        crate::app::Dialog::Connect(dialog) => dialog.step == Step::Connected,
        crate::app::Dialog::Pair(dialog) => dialog
            .paired
            .as_ref()
            .is_some_and(|paired| paired.p2p && app.sponsor_notice),
        _ => false,
    }
}

/// The new connection form: how the box is reached, its name, its command
/// for a box reached by one, what that means, and what is wrong.
fn form(theme: &Theme, dialog: &ConnectDialog, width: usize) -> Parts {
    let form = &dialog.form;
    let focused = form.field == Field::Reach;
    let mut body = vec![reach_row(theme, form.reach, focused, width)];
    if form.reach == Reach::P2p {
        // The pairing code is a secret, so the row shows its start and
        // length.
        body.push(input_row(
            theme,
            "Code",
            &p2p_code_shown(form.p2p_code.expose()),
            "paste it here",
            form.field == Field::P2pCode,
            width,
        ));
    }
    let name_hint = match form.reach {
        Reach::P2p => "optional, the box's own name if empty",
        Reach::Ssh => "hetzner or me@203.0.113.4",
        Reach::Command => "a name for it, like acme",
    };
    // A pairing code typed into the other rows is masked there too.
    let name_shown = row_shown(&form.name, false);
    body.push(input_row(
        theme,
        "Name",
        &name_shown,
        name_hint,
        form.field == Field::Name,
        width,
    ));
    if form.reach == Reach::Command {
        body.push(input_row(
            theme,
            "Command",
            &row_shown(&form.command, true),
            "docker exec -i acme devlanes tunnel --stdio",
            form.field == Field::Command,
            width,
        ));
    }
    body.push(Line::from(""));
    let name = match clean(form.name.trim()) {
        name if name.is_empty() || name_shown != form.name => "<name>".to_owned(),
        name => name,
    };
    let about = match form.reach {
        Reach::P2p => vec![
            "Press p in the box's Boxes view to get a pairing code, or run devlanes daemon \
             pair there."
                .to_owned(),
        ],
        Reach::Ssh => vec![format!(
            "devlanes runs ssh {name}, so your SSH config applies."
        )],
        Reach::Command => vec![
            "The command must run devlanes tunnel --stdio in the box.".to_owned(),
            format!("devlanes saves it as remote.boxes.{name}.command."),
        ],
    };
    for line in about {
        body.extend(wrapped(&line, width, Style::new()));
    }
    if form.configured().is_some() {
        body.push(Line::from(""));
        body.extend(wrapped(
            &format!(
                "{} has a command in config.yaml, so devlanes runs that instead of ssh.",
                clean(form.name.trim())
            ),
            width,
            theme.tone(Tone::Attention),
        ));
    }
    if let Some(error) = &form.error {
        body.push(Line::from(""));
        body.extend(wrapped(error, width, theme.tone(Tone::Attention)));
    }
    if let Some(note) = form.p2p_code_note() {
        let tone = if note == crate::connect::READY_TO_PAIR {
            Tone::Ok
        } else {
            Tone::Attention
        };
        body.push(Line::from(""));
        body.extend(wrapped(note, width, theme.tone(tone)));
    }
    let mut pairs = vec![("tab", "next field")];
    if focused {
        pairs.push(("←→", "change"));
    }
    let enter = if form.reach == Reach::P2p {
        "pair"
    } else {
        "connect"
    };
    pairs.extend([("enter", enter), ("esc", "cancel")]);
    ("connect a box".to_owned(), body, vec![keys(theme, &pairs)])
}

/// The attached `connect` while the link settles: its state, the last
/// error, ssh's notices, and that closing leaves it to the daemon.
fn waiting(app: &App, dialog: &ConnectDialog, width: usize) -> Parts {
    let theme = &app.theme;
    let link = &dialog.link;
    // Until the box is named, the daemon is pairing with it.
    let words = if dialog.p2p && dialog.paired.is_none() {
        "pairing with the box…".to_owned()
    } else {
        link.words()
    };
    let mut body = vec![Line::from(vec![
        Span::styled(
            format!("{} ", theme.spinner(app.spin)),
            theme.tone(Tone::Busy),
        ),
        Span::raw(words),
    ])];
    if let Some(paired) = &dialog.paired {
        body.extend(wrapped(&paired.words(), width, Style::new()));
        if let Some(held) = paired.held_words() {
            body.extend(wrapped(&held, width, theme.quiet()));
        }
    }
    if let Some(error) = &link.error {
        body.extend(wrapped(error, width, theme.tone(Tone::Attention)));
    }
    for note in &link.notes {
        body.extend(wrapped(note, width, theme.quiet()));
    }
    body.push(Line::from(""));
    body.extend(wrapped(
        "If you close this, the daemon finishes the attempt.",
        width,
        theme.quiet(),
    ));
    let title = match clean(&dialog.host) {
        host if host.is_empty() => "pair with a box".to_owned(),
        host => format!("connect {host}"),
    };
    (title, body, vec![keys(theme, &[("esc", "close")])])
}

/// A question of the box's link: a short pairing code in this modal's
/// words, anything else as ssh asked it, with the answer masked for a
/// secret.
fn question(theme: &Theme, host: &str, prompt: &Prompt, width: usize) -> Parts {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut body = Vec::new();
    let label = if prompt.kind == "code" {
        let new = prompt
            .text
            .first()
            .is_some_and(|line| line.starts_with("new "));
        let lead = if new {
            format!("{host} needs a new short pairing code.")
        } else {
            format!("{host} needs a short pairing code.")
        };
        body.extend(wrapped(&lead, width, bold));
        for line in [
            format!("On {host}, press p, then s, in its Boxes view."),
            "Or run devlanes daemon pair --short there.".to_owned(),
        ] {
            body.extend(wrapped(&line, width, Style::new()));
        }
        "Code"
    } else {
        body.extend(wrapped("ssh asks", width, theme.quiet()));
        for line in &prompt.text {
            body.extend(wrapped(line, width, Style::new()));
        }
        "Answer"
    };
    body.push(Line::from(""));
    let shown = if prompt.masked() {
        "•".repeat(prompt.input.chars().count())
    } else {
        prompt.input.clone()
    };
    body.push(input_row(theme, label, &shown, "", true, width));
    if prompt.masked() {
        body.push(Line::from(""));
        body.extend(wrapped(
            "The answer goes to ssh. devlanes does not keep it.",
            width,
            theme.quiet(),
        ));
    }
    let tail = vec![keys(theme, &[("enter", "send"), ("esc", "close")])];
    (format!("connect {host}"), body, tail)
}

/// `lines` centered in the dialog.
fn centered(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines.into_iter().map(Line::centered).collect()
}

/// `code` in as few lines as fit `width`, their lengths one character apart
/// at most: 180 characters in 64 columns read as three lines of 60, 250 as
/// two of 63 and two of 62. No spaces go inside, so a copy of one line is
/// part of the code.
fn even_lines(code: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let rows = chars.len().div_ceil(width.max(1)).max(1);
    let (base, longer) = (chars.len() / rows, chars.len() % rows);
    let mut lines = Vec::with_capacity(rows);
    let mut at = 0;
    for row in 0..rows {
        let len = base + usize::from(row < longer);
        lines.push(chars[at..at + len].iter().collect());
        at += len;
    }
    lines
}

/// `works once, expires in 9m 59s`, centered.
fn expiry(left: u64) -> Line<'static> {
    Line::raw(format!("works once, expires in {}", countdown(left))).centered()
}

/// The short pairing code with its countdown and what to run on the other
/// machine.
fn short_code_lines(code: &str, left: u64, width: usize) -> Vec<Line<'static>> {
    // Only the value is bold (R8), so it does not compete with the pairing
    // code above it.
    let mut body = vec![
        Line::from(vec![
            Span::raw("Short pairing code: "),
            Span::styled(code.to_owned(), Style::new().add_modifier(Modifier::BOLD)),
        ])
        .centered(),
        expiry(left),
        Line::from(""),
    ];
    // The command on a line of its own, so a wrap never splits it.
    body.extend(wrapped(
        "On a machine that connects over SSH or through a command, run:",
        width,
        Style::new(),
    ));
    body.extend(wrapped(
        &format!("  devlanes remote connect <box> --code {code}"),
        width,
        Style::new(),
    ));
    body
}

/// The short pairing code part of the modal: how to ask for it, the
/// request in flight, the code, the pause after wrong codes, or the error.
fn short_lines(
    app: &App,
    dialog: &PairDialog,
    short: Option<&Short>,
    width: usize,
) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    match short {
        // The key row offers `s`; docs/reference/tui.md says who needs it.
        None => Vec::new(),
        Some(Short::Asking) => vec![
            Line::from(vec![
                Span::styled(
                    format!("{} ", theme.spinner(app.spin)),
                    theme.tone(Tone::Busy),
                ),
                Span::raw("getting a short pairing code…"),
            ])
            .centered(),
        ],
        Some(Short::Code {
            code,
            valid_ms,
            since,
            ..
        }) => match dialog.short_code() {
            Some(_) => short_code_lines(code, dialog.left_since(*valid_ms, *since), width),
            None => centered(wrapped("This short pairing code expired.", width, bold)),
        },
        Some(Short::Paused { wait_ms, since }) => {
            let left = dialog.left_since(*wait_ms, *since);
            let mut lines = wrapped(
                "Short pairing codes are paused after 5 wrong codes.",
                width,
                theme.tone(Tone::Attention),
            );
            if left > 0 {
                lines.extend(wrapped(
                    &format!("s works again in {}.", countdown(left)),
                    width,
                    Style::new(),
                ));
            }
            lines
        }
        Some(Short::Failed(worded)) => {
            let mut lines = wrapped(
                &format!("No short pairing code: {}", worded.summary),
                width,
                theme.tone(Tone::Failure),
            );
            for detail in &worded.detail {
                lines.extend(wrapped(detail, width, Style::new()));
            }
            lines
        }
    }
}

/// Why there is no pairing code, in the modal's words, and the TUI's keys
/// for a restart where the daemon names the CLI's.
fn no_p2p_code_lines(theme: &Theme, no_p2p_code: &NoP2pCode, width: usize) -> Vec<Line<'static>> {
    let attention = theme.tone(Tone::Attention);
    let (why, fix) = match no_p2p_code {
        NoP2pCode::OldDaemon => (
            "No pairing code: the daemon running here is older than this devlanes.".to_owned(),
            Some("Close this, then press D, then R to restart it.".to_owned()),
        ),
        NoP2pCode::NeedsRestart { reason, when } => (
            format!("No pairing code: {reason}."),
            Some(format!(
                "Close this, then press D, then R to restart the daemon{when}."
            )),
        ),
        NoP2pCode::Failed { message, .. } => (format!("No pairing code: {message}"), None),
    };
    let mut lines = wrapped(&why, width, attention);
    if let Some(fix) = fix {
        lines.extend(wrapped(&fix, width, Style::new()));
    }
    lines
}

/// The pairing code first, with what to do with it on the other machine,
/// or why there is none. The short pairing code for a machine that reaches
/// this one over SSH or through a command follows.
fn offer(app: &App, dialog: &PairDialog, offer: &Offer, width: usize) -> Parts {
    let theme = &app.theme;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let p2p_code = dialog.p2p_code();
    let short = dialog.short_code();
    let mut body = Vec::new();
    if let (Some(text), Some(offered)) = (p2p_code, &offer.p2p_code) {
        body.extend(wrapped(
            "Press n in the other machine's Boxes view and paste this code.",
            width,
            Style::new(),
        ));
        body.push(Line::from(""));
        // A mouse copy brings the modal's borders and line breaks, which
        // the connect form drops; `y` copies the code whole.
        body.extend(
            even_lines(text, width)
                .into_iter()
                .map(|line| Line::styled(line, bold).centered()),
        );
        body.push(expiry(dialog.left(offered.valid_ms)));
    } else if offer.p2p_code.is_some() {
        body.extend(centered(wrapped("This pairing code expired.", width, bold)));
    }
    if let Some(no_p2p_code) = &offer.no_p2p_code {
        body.extend(no_p2p_code_lines(theme, no_p2p_code, width));
    }
    let short_body = short_lines(app, dialog, offer.short.as_ref(), width);
    if !short_body.is_empty() {
        body.push(Line::from(""));
        body.extend(short_body);
    }
    let mut pairs = Vec::new();
    match (p2p_code.is_some(), short.is_some()) {
        (true, true) => pairs.extend([("y", "copy"), ("c", "copy short")]),
        (true, false) => pairs.push(("y", "copy")),
        (false, true) => pairs.push(("y", "copy short")),
        (false, false) => {}
    }
    if !dialog.asking() {
        // With a short code on screen, `s` replaces it.
        pairs.push((
            "s",
            if short.is_some() {
                "new short"
            } else {
                "short pairing code"
            },
        ));
    }
    pairs.extend([("p", "new code"), ("esc", "close")]);
    (TITLE.to_owned(), body, vec![keys(theme, &pairs)])
}

/// The pairing modal's title.
const TITLE: &str = "pairing code";

/// The pairing modal once a machine paired with a code it showed: `studio is
/// paired`, or `studio is paired and connected` once its tunnel is up. A
/// pairing peer to peer adds the sponsor notice when `sponsor` is on, with
/// `choice` selected.
fn paired_parts(
    theme: &Theme,
    paired: &PairedClient,
    sponsor: bool,
    choice: usize,
    width: usize,
) -> Parts {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let line = if paired.connected {
        format!("{} is paired and connected", paired.name)
    } else {
        format!("{} is paired", paired.name)
    };
    // A sentence, so at the left as R4 and R7 put one.
    let mut body = wrapped(&line, width, bold);
    if paired.p2p && sponsor {
        body.extend(sponsor_lines(theme, width));
        return (
            "paired".to_owned(),
            body,
            sponsor_tail(theme, choice, width),
        );
    }
    (
        "paired".to_owned(),
        body,
        vec![keys(theme, &[("enter", "close")])],
    )
}

/// The pairing modal: the pairing code with its countdown and what to do
/// on the other machine, the short pairing code once asked for, or why this
/// machine gives none. Once a machine paired with a code it showed, only
/// that.
pub(super) fn pair(app: &App, dialog: &PairDialog, width: usize) -> Parts {
    let theme = &app.theme;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let close = ("esc", "close");
    if let Some(paired) = &dialog.paired {
        return paired_parts(
            theme,
            paired,
            app.sponsor_notice,
            dialog.sponsor_choice,
            width,
        );
    }
    let (body, pairs) = match &dialog.state {
        PairState::Loading => (vec![Line::raw("getting a pairing code…")], vec![close]),
        PairState::Offer(state) => return offer(app, dialog, state, width),
        PairState::Off { invalid } => {
            let mut body = wrapped("Connections to this machine are off.", width, bold);
            let why = if *invalid {
                "config.yaml has invalid remote settings. Run devlanes doctor to see them."
            } else {
                "Turn on remote.allow_connections to pair another machine."
            };
            body.extend(wrapped(why, width, Style::new()));
            (body, vec![("o", "options"), close])
        }
        PairState::Failed(worded) => {
            let mut body = wrapped(&worded.summary, width, theme.tone(Tone::Failure));
            for detail in &worded.detail {
                body.extend(wrapped(detail, width, Style::new()));
            }
            (body, vec![("p", "try again"), close])
        }
    };
    (TITLE.to_owned(), body, vec![keys(theme, &pairs)])
}
