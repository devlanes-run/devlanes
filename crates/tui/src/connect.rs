//! The boxes view's modals: connecting to a box with a pairing code, its SSH
//! name or a command, with each question its link asks on the way (an ssh
//! passphrase, a host key, a short pairing code), and the pairing code
//! another machine needs to connect to this one. They hold what the modal
//! shows and turn keys into [`Action`]s; the app runs the effects.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::keys::{KeyCode, KeyEvent, KeyModifiers};
use crate::text;
use crate::words::Worded;

use devlanes_cli::{is_cut_p2p_code, is_p2p_code};
use devlanes_proto::remote::{
    P2P_CODE_PREFIX, P2P_CODE_TEXT_MAX, holds_p2p_code, is_p2p_code_text, is_whole_p2p_code,
};

/// How a new box is reached.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reach {
    /// A pairing code from `devlanes daemon pair` on the box: this machine
    /// pairs with the box and reaches it peer to peer.
    #[default]
    P2p,
    /// The name is an SSH destination, as `ssh <name>` takes it.
    Ssh,
    /// A command runs `devlanes tunnel --stdio` in the box, saved as
    /// `remote.boxes.<name>.command`.
    Command,
}

impl Reach {
    /// The next way in the reach row, `-1` for the one before, wrapping.
    fn step(self, delta: i8) -> Self {
        const ALL: [Reach; 3] = [Reach::P2p, Reach::Ssh, Reach::Command];
        let at = ALL.iter().position(|reach| *reach == self).unwrap_or(0);
        let next = if delta < 0 {
            at + ALL.len() - 1
        } else {
            at + 1
        };
        ALL[next % ALL.len()]
    }
}

/// The row of the form that takes keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Field {
    /// Pairing code, SSH name or command.
    Reach,
    /// Where the pairing code is pasted, the first row a new form types
    /// into.
    #[default]
    P2pCode,
    Name,
    Command,
}

/// A pairing code as pasted or sent. It is a secret until it is used or
/// expires, so debug output shows its length only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct P2pCodeText(String);

impl P2pCodeText {
    /// `text`, as sent to the daemon.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The pairing code itself, for the request that sends it and the
    /// clipboard.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for P2pCodeText {
    /// The length only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "P2pCodeText({} chars)", self.0.chars().count())
    }
}

/// The pairing code row as the form shows it: the prefix and the length, never
/// the rest, so the secret is not left on screen. `dlp1… 177 characters`,
/// counted as it will be sent.
pub fn p2p_code_shown(typed: &str) -> String {
    let typed = pasted_p2p_code(typed);
    let count = typed.chars().count();
    if count <= P2P_CODE_PREFIX.len() {
        return text::clean(&typed);
    }
    let start: String = typed.chars().take(P2P_CODE_PREFIX.len()).collect();
    format!("{}… {count} characters", text::clean(&start))
}

/// A pairing code as pasted: no whitespace or box-drawing characters
/// anywhere, since a terminal that wraps a long line adds line breaks or
/// spaces inside it, a mouse copy from the pair dialog picks up its borders
/// (`│`, or `|` with ASCII glyphs), and no pairing code holds any of them;
/// and without
/// the quotes or backticks a copy from Markdown brings at its ends, as the
/// CLI trims them.
fn pasted_p2p_code(typed: &str) -> String {
    let joined: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && !('\u{2500}'..='\u{257f}').contains(c) && *c != '|')
        .collect();
    devlanes_cli::pasted(&joined).to_owned()
}

/// Whether typed text holds a pairing code or the start of one, cleaned as
/// [`pasted_p2p_code`] cleans it: what no row may show or send as a name.
/// The prefix counts anywhere when 20 or more base32 characters follow,
/// so text in front of a pairing code (`it:dlp1…`) does not hide it.
fn p2p_code_like(typed: &str) -> bool {
    let cleaned = pasted_p2p_code(typed);
    if holds_p2p_code(&cleaned) || is_cut_p2p_code(&cleaned) {
        return true;
    }
    let lower = cleaned.to_ascii_lowercase();
    let prefix = P2P_CODE_PREFIX;
    lower.match_indices(prefix).any(|(at, _)| {
        lower[at + prefix.len()..]
            .chars()
            .take_while(|c| matches!(c, 'a'..='z' | '2'..='7'))
            .count()
            >= 20
    })
}

/// A name or command row's text as the form shows it: masked like the
/// pairing code row when it holds a pairing code, so one typed or pasted
/// there is never on screen. The command row is checked as typed, words
/// apart, so a long command never reads as a pairing code.
pub fn row_shown(typed: &str, command: bool) -> String {
    let masked = if command {
        holds_p2p_code(typed)
    } else {
        p2p_code_like(typed)
    };
    if masked {
        p2p_code_shown(typed)
    } else {
        typed.to_owned()
    }
}

/// Characters the pairing code row takes: twice the longest pairing code,
/// which leaves room for the borders and line breaks of a copy and keeps
/// the cleaning of each typed character cheap when a huge paste arrives as
/// key presses.
const P2P_CODE_ROW_MAX: usize = 2 * P2P_CODE_TEXT_MAX;

/// Whether `p2p_code`, cleaned, starts with the pairing code prefix.
fn prefixed(p2p_code: &str) -> bool {
    let prefix = P2P_CODE_PREFIX;
    p2p_code
        .get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// The pairing code row's text cleaned, and what the row's note says
/// about it.
fn p2p_code_note(typed: &str) -> Option<&'static str> {
    let p2p_code = pasted_p2p_code(typed);
    if p2p_code.len() > P2P_CODE_TEXT_MAX {
        return Some(
            "This is longer than any pairing code. Press ctrl+u to clear it, then paste the \
             pairing code again.",
        );
    }
    if !prefixed(&p2p_code) {
        return None;
    }
    if is_whole_p2p_code(&p2p_code) {
        return Some(READY_TO_PAIR);
    }
    (is_cut_p2p_code(&p2p_code) || is_p2p_code(&p2p_code)).then_some(NOT_WHOLE)
}

/// The note on a whole pairing code.
pub const READY_TO_PAIR: &str = "Press enter to pair.";

/// The note on a pairing code that starts right but is not whole: cut
/// short, or as long as one with a character changed, which the checksum
/// cannot tell apart.
const NOT_WHOLE: &str = "This pairing code is incomplete or damaged. Paste the rest, or copy it \
     again on the box (y in its pair dialog).";

/// The new connection form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    pub reach: Reach,
    pub field: Field,
    /// The pasted pairing code, sent once and then dropped from the form.
    pub p2p_code: P2pCodeText,
    pub name: String,
    /// The command as typed, split like a shell line when sent.
    pub command: String,
    /// What is wrong with what was sent, or what Enter again would do.
    pub error: Option<String>,
    /// `remote.boxes` of the user config: each box's command by name.
    pub known: BTreeMap<String, Vec<String>>,
    /// Boxes with a link in the daemon now, which keeps its command until it
    /// is disconnected.
    pub live: Vec<String>,
    /// The box whose configured command Enter replaces, once asked.
    replace: Option<String>,
    /// Enter refused what the form held, so a whole pairing code after it
    /// says Enter now pairs; before that the key row says so.
    refused: bool,
}

/// What the form asks for once it is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Submit {
    /// Connect to the box by its name, with the command the config has for
    /// it if any.
    Connect(String),
    /// Save the box's new command to the user config, then connect.
    Save(String, Vec<String>),
    /// Pair with the box the pairing code names, under `name` or the box's
    /// own name.
    Pair(P2pCodeText, Option<String>),
}

impl Form {
    /// The rows Tab moves through, top to bottom.
    fn fields(&self) -> Vec<Field> {
        match self.reach {
            Reach::P2p => vec![Field::Reach, Field::P2pCode, Field::Name],
            Reach::Ssh => vec![Field::Reach, Field::Name],
            Reach::Command => vec![Field::Reach, Field::Name, Field::Command],
        }
    }

    /// The text field with the focus, if a text field has it. Typing there
    /// takes back a question about replacing a command.
    fn text(&mut self) -> Option<&mut String> {
        self.replace = None;
        match self.field {
            Field::Reach => None,
            Field::P2pCode => Some(&mut self.p2p_code.0),
            Field::Name => Some(&mut self.name),
            Field::Command => Some(&mut self.command),
        }
    }

    /// After an edit of the pairing code row: what Enter said last is gone, and
    /// the row's note says what the text is now.
    fn edited(&mut self) {
        if self.field == Field::P2pCode {
            self.error = None;
        }
    }

    /// What the pairing code row's note says while nothing else is shown:
    /// whether the text is a whole pairing code yet.
    pub fn p2p_code_note(&self) -> Option<&'static str> {
        (self.reach == Reach::P2p && self.error.is_none())
            .then(|| p2p_code_note(&self.p2p_code.0))
            .flatten()
            .filter(|note| *note != READY_TO_PAIR || self.refused)
    }

    /// The configured command of the SSH name typed, which `connect` uses
    /// instead of ssh.
    pub fn configured(&self) -> Option<&Vec<String>> {
        match self.reach {
            Reach::Ssh => self.known.get(self.name.trim()),
            Reach::P2p | Reach::Command => None,
        }
    }

    /// What Enter sends for a pairing code, or what is wrong in words.
    /// Nothing here repeats what was pasted, which may be most of a pairing
    /// code. The name follows the daemon's rule for names of paired boxes;
    /// the daemon words what it refuses beyond that.
    fn submit_p2p_code(&mut self) -> Result<Submit, String> {
        let p2p_code = pasted_p2p_code(&self.p2p_code.0);
        if p2p_code.is_empty() {
            return Err(
                "Paste the pairing code from the box here. Press p in the box's Boxes \
                        view to get one."
                    .into(),
            );
        }
        // The form opens on this row, so a typed SSH name lands here first.
        if !prefixed(&p2p_code) && !holds_p2p_code(&p2p_code) {
            self.name = self.p2p_code.0.trim().to_owned();
            self.p2p_code = P2pCodeText::default();
            self.reach = Reach::Ssh;
            self.field = Field::Name;
            return Err(
                "That is not a pairing code. It moved to the Name row as an SSH name. Press \
                        enter to connect over SSH."
                    .into(),
            );
        }
        // Only a whole pairing code goes out; Enter on part of one says so.
        if let Some(note) = p2p_code_note(&self.p2p_code.0).filter(|note| *note != READY_TO_PAIR) {
            return Err(note.into());
        }
        // A mistyped prefix in front of most of a pairing code.
        if !prefixed(&p2p_code) {
            return Err(
                "This is not a pairing code. A pairing code starts with dlp1. Copy it \
                        again on the box (y in its pair dialog)."
                    .into(),
            );
        }
        if !is_whole_p2p_code(&p2p_code) {
            return Err(
                "This starts like a pairing code but is too short. Copy it again on \
                        the box (y in its pair dialog). For a box with this SSH name, choose over \
                        SSH in the Reach row."
                    .into(),
            );
        }
        let name = self.name.trim();
        if !name.is_empty()
            && (name.len() > 63
                || name.starts_with('-')
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        {
            return Err(
                "A box name is 1 to 63 letters, digits, - and _, and cannot start with -. Leave \
                 it empty for the box's own name."
                    .into(),
            );
        }
        let name = (!name.is_empty()).then(|| name.to_owned());
        self.p2p_code = P2pCodeText::default();
        Ok(Submit::Pair(P2pCodeText(p2p_code), name))
    }

    /// What Enter sends, or what is wrong in words. A command that would
    /// replace the configured one is asked about first, and a box with a link
    /// keeps its command until it is disconnected, so it is not saved then.
    pub(crate) fn submit(&mut self) -> Result<Submit, String> {
        if self.reach == Reach::P2p {
            return self.submit_p2p_code();
        }
        // A pairing code typed or pasted as key presses into the name or
        // the command row would be shown and sent as a host: it moves to its
        // row. A command moves only when it is nothing but pairing code
        // text, so one that carries a long token keeps what was typed.
        let in_command = is_p2p_code_text(self.command.trim());
        if p2p_code_like(&self.name) || in_command {
            let text = if in_command {
                std::mem::take(&mut self.command)
            } else {
                std::mem::take(&mut self.name)
            };
            self.p2p_code = P2pCodeText(pasted_p2p_code(&text));
            self.reach = Reach::P2p;
            self.field = Field::P2pCode;
            return Err(
                "That is a pairing code. It moved to the Code row. Press enter to pair with it."
                    .into(),
            );
        }
        let name = self.name.trim().to_owned();
        if name.is_empty() {
            return Err("Type the box's name.".into());
        }
        if name.starts_with('-') || name.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("A box name cannot start with - or hold spaces.".into());
        }
        if self.reach == Reach::Ssh {
            return Ok(Submit::Connect(name));
        }
        // The name becomes a key of remote.boxes in config.yaml.
        if name.len() > 63
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(
                "A box reached through a command needs a name of 1 to 63 letters, digits, - and _."
                    .into(),
            );
        }
        let command = split_command(&self.command)?;
        if command.is_empty() {
            return Err("Type the command that runs devlanes tunnel --stdio in the box.".into());
        }
        let known = self.known.get(&name);
        if known == Some(&command) {
            return Ok(Submit::Connect(name));
        }
        if self.live.contains(&name) {
            return Err(format!(
                "{name} is connected now. Press d on it to disconnect it first."
            ));
        }
        if let Some(old) = known
            && self.replace.as_deref() != Some(name.as_str())
        {
            self.replace = Some(name.clone());
            return Err(format!(
                "config.yaml already runs {} for {name}. Press enter again to replace it.",
                old.join(" ")
            ));
        }
        Ok(Submit::Save(name, command))
    }
}

/// An answer to a prompt, kept out of debug output since it may be a
/// passphrase.
#[derive(Clone, PartialEq, Eq)]
pub struct Answer(pub String);

impl std::fmt::Debug for Answer {
    /// The length only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Answer({} bytes)", self.0.len())
    }
}

/// A question the box's link asks while the modal is attached.
#[derive(Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Where the answer goes, as the daemon's `remote.prompt` names it.
    pub stream_id: u64,
    /// `code` for a pairing code, `secret` for a passphrase or password
    /// (shown masked), anything else for text such as a host key's yes.
    pub kind: String,
    /// What ssh or the daemon asked, cleaned, one entry per line.
    pub text: Vec<String>,
    pub input: String,
    /// The link's attempt when it asked; a state of another attempt means
    /// the question is gone.
    pub attempt: Option<u64>,
}

impl std::fmt::Debug for Prompt {
    /// Everything but what was typed, which may be a passphrase.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prompt")
            .field("stream_id", &self.stream_id)
            .field("kind", &self.kind)
            .field("text", &self.text)
            .field(
                "input",
                &format_args!("{} chars", self.input.chars().count()),
            )
            .field("attempt", &self.attempt)
            .finish()
    }
}

impl Prompt {
    /// Whether the answer is shown as dots.
    pub fn masked(&self) -> bool {
        self.kind == "secret"
    }
}

/// The link's last state, as `remote.state` events describe it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Link {
    pub state: String,
    pub attempt: Option<u64>,
    pub error: Option<String>,
    pub retry_in_ms: Option<u64>,
    /// Seconds since the state arrived, so a retry counts down.
    pub age: u64,
    /// Lines of the notices ssh printed on the way, such as a host key it added.
    pub notes: Vec<String>,
}

impl Link {
    /// Takes a `remote.state` event's data.
    pub fn update(&mut self, data: &Value) {
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(text::clean);
        self.state = text("state").unwrap_or_default();
        self.attempt = data.get("attempt").and_then(Value::as_u64);
        self.error = text("error")
            .map(|error| error.replace('`', ""))
            .filter(|error| !error.is_empty());
        self.retry_in_ms = data.get("retry_in_ms").and_then(Value::as_u64);
        self.age = 0;
    }

    /// The state in words: `connecting…`, `next try in 4s`.
    pub fn words(&self) -> String {
        match self.state.as_str() {
            "" | "connecting" => match self.attempt {
                Some(attempt) if attempt > 1 => format!("connecting, try {attempt}…"),
                _ => "connecting…".into(),
            },
            "reconnecting" => next_try(self.retry_in_ms, self.age),
            "needs_auth" => "waiting for a sign-in…".into(),
            "needs_pairing" => "waiting to pair again…".into(),
            "connected" => "connected".into(),
            state => text::clean(&state.replace('_', " ")),
        }
    }
}

/// `next try in 4s`, or `trying again now` once the wait is over: how long a
/// link waits for its next attempt, `retry_in_ms` from `age` seconds ago.
pub fn next_try(retry_in_ms: Option<u64>, age: u64) -> String {
    let left = retry_in_ms.map(|ms| ms.saturating_sub(age * 1000).div_ceil(1000));
    match left {
        Some(seconds) if seconds > 0 => format!("next try in {seconds}s"),
        _ => "trying again now".into(),
    }
}

/// One step of the connect modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The new connection form ([`ConnectDialog::form`]).
    Form,
    /// The box's command is being written to config.yaml.
    Saving,
    /// `connect` is attached and the link has not settled.
    Waiting,
    /// The link asks something; the answer goes back on the connection.
    Prompt(Prompt),
    /// Connecting ended without a connection.
    Failed(Worded),
    /// A pairing with a pairing code connected: the sponsor notice,
    /// until it is closed.
    Connected,
}

/// The connect modal: the form, then the attached `connect` with its states,
/// questions and outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectDialog {
    /// The box, once sent; empty on the form.
    pub host: String,
    /// The `connect` this modal follows; messages of an earlier one are stale.
    pub generation: u64,
    pub form: Form,
    pub link: Link,
    pub step: Step,
    /// The `connect` pairs with a pairing code; [`ConnectDialog::host`] stays empty
    /// until its first state names the box.
    pub p2p: bool,
    /// What the pairing answered, once the box has a name here.
    pub paired: Option<Paired>,
    /// The selected [`crate::app::SPONSOR_CHOICES`] row in
    /// [`Step::Connected`].
    pub sponsor_choice: usize,
}

/// `paired` of a `connect` with a pairing code: the name the box is kept
/// under here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Paired {
    pub name: String,
    /// This machine was paired with the box before and kept that name.
    pub kept: bool,
    /// A typed name was ignored for the kept one.
    pub name_ignored: bool,
    /// The name the box would have had, which an earlier pairing
    /// holds, so this one got a suffix; `None` from older daemons too.
    pub held_by_pairing: Option<String>,
}

impl Paired {
    /// `paired` of a `remote.state` event or a `connect` answer.
    pub fn of(data: &Value) -> Option<Self> {
        let paired = data.get("paired")?;
        let flag = |key: &str| paired.get(key).and_then(Value::as_bool) == Some(true);
        Some(Self {
            name: text::clean(paired.get("name")?.as_str()?),
            kept: flag("kept"),
            name_ignored: flag("name_ignored"),
            held_by_pairing: paired
                .get("held_by_pairing")
                .and_then(Value::as_str)
                .map(text::clean)
                .filter(|held| !held.is_empty()),
        })
    }

    /// Why the box got a suffix, and the way out when the earlier pairing
    /// was this box under an older key: the TUI's `f` on that box, which is
    /// listed as long as it is paired.
    pub fn held_words(&self) -> Option<String> {
        // A re-pair of the same key keeps its name, so the suffix stays
        // until this pairing is forgotten too.
        let name = &self.name;
        self.held_by_pairing.as_ref().map(|held| {
            // The name this pairing asked for is the stored one without the
            // daemon's `-2` to `-9`, which may differ in case from the
            // holder's; without a suffix, the holder's spelling.
            let wanted = name
                .rsplit_once('-')
                .filter(|(_, n)| matches!(n.as_bytes(), [b'2'..=b'9']))
                .map_or(held.as_str(), |(base, _)| base);
            format!(
                "{held} is kept by an earlier pairing. If that was this box before its key \
                 changed, select {held} in the Boxes view and press f to forget it. This box \
                 stays {name}. To have it as {wanted}, forget {name} too and pair again with a \
                 new pairing code."
            )
        })
    }

    /// The name the box is kept under, in a sentence: `This machine keeps
    /// the box as acme.`, and when an earlier pairing's name was kept, so.
    pub fn words(&self) -> String {
        let name = &self.name;
        match (self.kept, self.name_ignored) {
            (true, true) => format!(
                "This machine was paired with the box before and keeps its name {name}, so the \
                 name you typed was ignored."
            ),
            (true, false) => {
                format!("This machine was paired with the box before and keeps its name {name}.")
            }
            (false, _) => format!("Paired. This machine keeps the box as {name}."),
        }
    }
}

/// What a key in the connect modal asks the app for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Stay,
    /// Close; a `connect` it follows stays in the daemon.
    Close,
    /// Connect to [`ConnectDialog::host`].
    Connect,
    /// Save the command for [`ConnectDialog::host`], then connect.
    Save(Vec<String>),
    /// Pair with the box `p2p_code` names, under `name`, then connect it.
    Pair {
        p2p_code: P2pCodeText,
        name: Option<String>,
    },
    /// Send `answer` for the prompt on `stream_id`.
    Answer {
        stream_id: u64,
        answer: Answer,
    },
}

impl ConnectDialog {
    /// The empty form.
    pub fn new() -> Self {
        Self {
            host: String::new(),
            generation: 0,
            form: Form::default(),
            link: Link::default(),
            step: Step::Form,
            p2p: false,
            paired: None,
            sponsor_choice: 0,
        }
    }

    /// Whether Enter on a failed pairing goes back to the form for the
    /// pairing code again: the box has no name here to connect to yet.
    pub fn pastes_again(&self) -> bool {
        self.p2p && self.paired.is_none()
    }

    /// Following a `connect` to `host` from the start, for a box the view
    /// lists already.
    pub fn following(host: &str) -> Self {
        Self {
            host: host.to_owned(),
            step: Step::Waiting,
            ..Self::new()
        }
    }

    /// Whether a `connect` is attached, so closing leaves it to the daemon.
    pub fn attached(&self) -> bool {
        matches!(self.step, Step::Waiting | Step::Prompt(_))
    }

    /// Whether a text field has the keys: a row of the form other than how
    /// the box is reached, or the answer to a question.
    pub fn takes_text(&self) -> bool {
        match self.step {
            Step::Form => self.form.field != Field::Reach,
            Step::Prompt(_) => true,
            _ => false,
        }
    }

    /// Whether a spinner turns in the modal.
    pub fn busy(&self) -> bool {
        matches!(self.step, Step::Saving | Step::Waiting)
    }

    /// Whether a click outside the modal is ignored rather than closing it:
    /// while it saves, which takes a moment, and while it asks something,
    /// which a stray click must not cancel.
    pub fn holds_clicks(&self) -> bool {
        matches!(self.step, Step::Saving | Step::Prompt(_))
    }

    /// Takes a key.
    pub fn key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // Saving takes milliseconds, and then the box connects.
        if self.step == Step::Saving {
            return Action::Stay;
        }
        if key.code == KeyCode::Esc {
            return Action::Close;
        }
        match &mut self.step {
            Step::Form => self.form_key(key, ctrl),
            Step::Prompt(prompt) => match key.code {
                KeyCode::Enter => Action::Answer {
                    stream_id: prompt.stream_id,
                    // An empty frame cancels, so an empty answer is a newline.
                    answer: Answer(format!("{}\n", prompt.input)),
                },
                KeyCode::Backspace => {
                    prompt.input.pop();
                    Action::Stay
                }
                KeyCode::Char('u') if ctrl => {
                    prompt.input.clear();
                    Action::Stay
                }
                KeyCode::Char(c) if !ctrl => {
                    prompt.input.push(c);
                    Action::Stay
                }
                _ => Action::Stay,
            },
            Step::Failed(_) => match key.code {
                KeyCode::Enter if self.pastes_again() => {
                    self.step = Step::Form;
                    self.form.field = Field::P2pCode;
                    self.form.error = None;
                    Action::Stay
                }
                KeyCode::Enter => Action::Connect,
                KeyCode::Char('q') => Action::Close,
                _ => Action::Stay,
            },
            Step::Saving | Step::Waiting => Action::Stay,
            // The app takes the sponsor notice's keys before this.
            Step::Connected => match key.code {
                KeyCode::Enter | KeyCode::Char('q') => Action::Close,
                _ => Action::Stay,
            },
        }
    }

    /// Keys on the form: Tab moves between the rows, left, right and space
    /// switch how the box is reached, Enter sends it.
    fn form_key(&mut self, key: KeyEvent, ctrl: bool) -> Action {
        let form = &mut self.form;
        let fields = form.fields();
        let at = fields.iter().position(|f| *f == form.field).unwrap_or(1);
        match key.code {
            KeyCode::Tab | KeyCode::Down => form.field = fields[(at + 1) % fields.len()],
            KeyCode::BackTab | KeyCode::Up => {
                form.field = fields[(at + fields.len() - 1) % fields.len()];
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if form.field == Field::Reach => {
                form.reach = form
                    .reach
                    .step(if key.code == KeyCode::Left { -1 } else { 1 });
                form.error = None;
                form.replace = None;
            }
            KeyCode::Enter => match form.submit() {
                Ok(submit) => {
                    form.error = None;
                    return match submit {
                        Submit::Connect(host) => {
                            self.host = host;
                            self.p2p = false;
                            Action::Connect
                        }
                        Submit::Save(host, command) => {
                            self.host = host;
                            self.p2p = false;
                            Action::Save(command)
                        }
                        Submit::Pair(p2p_code, name) => {
                            self.host = String::new();
                            self.p2p = true;
                            self.paired = None;
                            Action::Pair { p2p_code, name }
                        }
                    };
                }
                Err(error) => {
                    form.error = Some(error);
                    form.refused = true;
                }
            },
            KeyCode::Backspace => {
                if let Some(text) = form.text() {
                    text.pop();
                }
                form.edited();
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(text) = form.text() {
                    text.clear();
                }
                form.edited();
            }
            // A huge paste that arrives as key presses stops at the limit.
            KeyCode::Char(_)
                if !ctrl
                    && form.field == Field::P2pCode
                    && form.p2p_code.0.chars().count() >= P2P_CODE_ROW_MAX => {}
            KeyCode::Char(c) if !ctrl => {
                if let Some(text) = form.text() {
                    text.push(c);
                }
                form.edited();
            }
            _ => {}
        }
        Action::Stay
    }

    /// Pasted text, into the field or answer that takes typing; line breaks
    /// are left out so a paste never sends. A pairing code pasted anywhere
    /// on the form goes to its row, so it is never shown in the name.
    pub fn paste(&mut self, pasted: &str) {
        let pasted: String = pasted.chars().filter(|c| !c.is_control()).collect();
        match &mut self.step {
            Step::Form if holds_p2p_code(&pasted_p2p_code(&pasted)) => {
                let form = &mut self.form;
                form.reach = Reach::P2p;
                form.field = Field::P2pCode;
                form.error = None;
                form.p2p_code = P2pCodeText(
                    pasted_p2p_code(&pasted)
                        .chars()
                        .take(P2P_CODE_ROW_MAX)
                        .collect(),
                );
            }
            Step::Form => {
                let code_row = self.form.field == Field::P2pCode;
                if let Some(text) = self.form.text() {
                    text.push_str(&pasted);
                    if code_row && text.chars().count() > P2P_CODE_ROW_MAX {
                        *text = text.chars().take(P2P_CODE_ROW_MAX).collect();
                    }
                }
                self.form.edited();
            }
            // A pairing code is never an answer to ssh, which may be a
            // passphrase.
            Step::Prompt(_) if holds_p2p_code(&pasted) => {}
            Step::Prompt(prompt) => prompt.input.push_str(&pasted),
            _ => {}
        }
    }

    /// Takes a `remote.prompt` event's data: a question to answer, or `None`
    /// for a notice, which is kept in [`Link::notes`] and needs an empty
    /// answer on the returned stream.
    pub fn prompt(&mut self, data: &Value) -> Option<u64> {
        let stream_id = data.get("stream_id").and_then(Value::as_u64)?;
        let kind = data
            .get("kind")
            .and_then(Value::as_str)
            .map(text::clean)
            .unwrap_or_default();
        let asked = text::clean_lines(data.get("prompt").and_then(Value::as_str).unwrap_or(""));
        if kind == "notify" {
            self.link.notes.extend(asked);
            return Some(stream_id);
        }
        self.step = Step::Prompt(Prompt {
            stream_id,
            kind,
            text: asked,
            input: String::new(),
            attempt: self.link.attempt,
        });
        None
    }

    /// Whether a `remote.state` event's data is about this modal's box. A
    /// pairing with a pairing code learns the box's name from its first state, which
    /// carries `paired`.
    pub fn follows(&mut self, data: &Value) -> bool {
        if self.p2p
            && self.paired.is_none()
            && let Some(paired) = Paired::of(data)
        {
            // The event's own `host` is the name the link goes by.
            self.host = data
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            self.paired = Some(paired);
        }
        !self.host.is_empty() && data.get("host").and_then(Value::as_str) == Some(&self.host)
    }

    /// Takes a `remote.state` event's data. A question stays open while the
    /// attempt that asked it goes on, so a state sent late for it does not
    /// take the question away.
    pub fn state(&mut self, data: &Value) {
        self.link.update(data);
        if let Step::Prompt(prompt) = &self.step
            && (self.link.state != "connecting" || self.link.attempt != prompt.attempt)
        {
            self.step = Step::Waiting;
        }
    }
}

impl Default for ConnectDialog {
    /// The empty form, as [`ConnectDialog::new`].
    fn default() -> Self {
        Self::new()
    }
}

/// `line` split into a program and its arguments, the way a shell splits
/// words: spaces separate them, single quotes keep everything and double
/// quotes keep spaces. A backslash is kept as it is, so Windows paths
/// (`C:\tools\x.exe`, `\\server\share`) type as they are, except that `\"`
/// is a quote. Inside double quotes a `\"` at the end of a word closes the
/// quotes instead, so `"C:\dir\"` is `C:\dir\`.
pub(crate) fn split_command(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    // A word started, even an empty `''`.
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err(unclosed()),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if chars.peek() == Some(&'"') => {
                            let mut ahead = chars.clone();
                            ahead.next();
                            // `\"` before the end of the word ends the quotes.
                            if ahead.peek().is_none_or(|next| next.is_whitespace()) {
                                word.push('\\');
                                chars.next();
                                break;
                            }
                            word.extend(chars.next());
                        }
                        Some(c) => word.push(c),
                        None => return Err(unclosed()),
                    }
                }
            }
            '\\' if chars.peek() == Some(&'"') => {
                started = true;
                word.extend(chars.next());
            }
            c => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

/// The error of a quote without its end.
fn unclosed() -> String {
    "A quote in the command is not closed.".into()
}

/// The pairing modal's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairState {
    /// `remote.pair` for the pairing code is out.
    Loading,
    /// The pairing code or why there is none, and the short pairing code
    /// once asked for.
    Offer(Offer),
    /// This machine turns clients away. `invalid` says the remote settings
    /// are invalid rather than `remote.allow_connections` being false.
    Off {
        invalid: bool,
    },
    Failed(Worded),
}

/// What `remote.pair` gave, as the modal shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Offer {
    pub p2p_code: Option<OfferedP2pCode>,
    /// Why there is no pairing code, while there is none.
    pub no_p2p_code: Option<NoP2pCode>,
    /// The short pairing code, once `s` asked for it.
    pub short: Option<Short>,
}

/// A pairing code for another machine and how long it is valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedP2pCode {
    pub text: P2pCodeText,
    pub valid_ms: u64,
    /// When the daemon issued it, by the daemon's clock.
    pub issued_at_ms: Option<u64>,
}

/// Why the modal shows no pairing code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoP2pCode {
    /// The daemon answered without a pairing code, as a daemon older than
    /// this devlanes does.
    OldDaemon,
    /// The daemon could not make one: its code and words.
    Failed { code: String, message: String },
    /// The daemon makes no pairing code until it restarts, as when it cannot
    /// read the clients paired with it: its reason and when to restart,
    /// without the CLI's restart command.
    NeedsRestart { reason: String, when: String },
}

/// The short pairing code of the modal, which `s` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Short {
    /// The request is out.
    Asking,
    /// The code, how long it was valid for and [`PairDialog::age`] when it
    /// arrived.
    Code {
        code: String,
        valid_ms: u64,
        since: u64,
        /// When the daemon issued it, by the daemon's clock.
        issued_at_ms: Option<u64>,
    },
    /// Wrong short codes paused them for `wait_ms` from `since`.
    Paused {
        wait_ms: u64,
        since: u64,
    },
    Failed(Worded),
}

/// The pairing modal (`p` in the boxes view).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairDialog {
    pub state: PairState,
    /// Seconds since the state arrived, for the countdowns.
    pub age: u64,
    /// Which request's answers this modal takes.
    pub generation: u64,
    /// When the last answer arrived, for [`PairDialog::too_soon`].
    pub answered_at: Option<web_time::Instant>,
    /// The machine that paired with a code this modal showed, once
    /// `remote.clients` lists it.
    pub paired: Option<PairedClient>,
    /// The selected [`crate::app::SPONSOR_CHOICES`] row while the sponsor
    /// notice shows.
    pub sponsor_choice: usize,
}

/// A machine that paired with a code the pairing modal showed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedClient {
    /// Its `dl_cid_…`, which the clients list selects it by.
    pub id: String,
    pub name: String,
    /// Whether a tunnel serves it now.
    pub connected: bool,
    /// It paired peer to peer, with the pairing code, so a relay helped.
    pub p2p: bool,
}

/// How long `p` waits after an answer before it asks again. Each request
/// mints a pairing code, and crossterm on Windows reports no key repeat, so
/// a held `p` would ask again after every answer, about ten times a second.
/// Nobody reads a pairing code in less than this.
pub const PAIR_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// How long a code in `value` is valid from its arrival: its `valid_ms`.
fn valid_ms(value: &Value) -> u64 {
    value
        .get("valid_ms")
        .and_then(Value::as_u64)
        .unwrap_or(devlanes_proto::remote::PAIRING_CODE_TTL_MS)
}

/// When the code in `value` was issued, by the daemon's clock: its
/// `expires_at_ms` less its `valid_ms`. `None` from a daemon that sends no
/// expiry.
fn issued_at_ms(value: &Value) -> Option<u64> {
    let expires = value.get("expires_at_ms").and_then(Value::as_u64)?;
    Some(expires.saturating_sub(valid_ms(value)))
}

/// Why there is no pairing code, from the error of the request.
fn no_p2p_code(code: &str, message: &str) -> NoP2pCode {
    let message = text::clean(message).replace('`', "");
    // Asking again cannot help until the daemon restarts, which the TUI
    // does with `D`, then `R`.
    if code == "p2p_unavailable"
        && let Some((reason, when)) = message.split_once("; run devlanes daemon restart")
    {
        // "No pairing code:" already says what a ", so ..." clause would. A
        // reason without one is kept whole.
        let reason = reason
            .split_once(", so ")
            .map_or(reason, |(cause, _)| cause);
        return NoP2pCode::NeedsRestart {
            reason: reason.to_owned(),
            when: when.trim_end_matches('.').to_owned(),
        };
    }
    NoP2pCode::Failed {
        code: text::clean(code),
        message,
    }
}

impl PairDialog {
    /// Waiting for a code.
    pub fn loading() -> Self {
        Self {
            state: PairState::Loading,
            age: 0,
            generation: 0,
            answered_at: None,
            paired: None,
            sponsor_choice: 0,
        }
    }

    /// Takes `remote.clients`' answer while the modal is open: a client
    /// paired since the pairing code shown was issued, peer to peer, or
    /// since the short pairing code was, over SSH or through a command, is
    /// the machine that used it. The newest such pairing wins.
    pub fn saw_clients(&mut self, clients: &crate::clients::Clients) {
        let PairState::Offer(offer) = &self.state else {
            return;
        };
        let p2p_since = offer.p2p_code.as_ref().and_then(|code| code.issued_at_ms);
        let short_since = match &offer.short {
            Some(Short::Code { issued_at_ms, .. }) => *issued_at_ms,
            _ => None,
        };
        let found = clients
            .items
            .iter()
            .filter(|client| client.paired)
            .filter(|client| {
                let since = if client.transport.as_deref() == Some("p2p") {
                    p2p_since
                } else {
                    short_since
                };
                matches!((client.paired_at_ms, since), (Some(at), Some(since)) if at >= since)
            })
            .max_by_key(|client| client.paired_at_ms);
        if let Some(client) = found {
            self.paired = Some(PairedClient {
                id: client.id.clone(),
                name: text::clean(&client.name),
                connected: client.connected(),
                p2p: client.transport.as_deref() == Some("p2p"),
            });
        }
    }

    /// Whether `p` at `now` comes within [`PAIR_AGAIN_AFTER`] of the last
    /// answer, so it asks nothing.
    pub fn too_soon(&self, now: web_time::Instant) -> bool {
        self.answered_at
            .is_some_and(|at| now.saturating_duration_since(at) < PAIR_AGAIN_AFTER)
    }

    /// Whether a request of this modal is out: the pairing code's, or the
    /// short pairing code's.
    pub fn asking(&self) -> bool {
        match &self.state {
            PairState::Loading => true,
            PairState::Offer(offer) => offer.short == Some(Short::Asking),
            _ => false,
        }
    }

    /// Takes `remote.pair`'s answer to a request for a pairing code. An
    /// answer without one comes from a daemon older than this devlanes,
    /// which ignores the request's `p2p_code`. A refusal that leaves the
    /// short pairing code possible keeps the modal open for `s`.
    /// `connections_off` is a state of its own, other errors are shown in
    /// words.
    pub fn answered(&mut self, result: Result<Value, crate::ApiError>) {
        self.age = 0;
        self.state = match result {
            Ok(value) => {
                let p2p_code = value.get("p2p_code").and_then(Value::as_str);
                PairState::Offer(match p2p_code {
                    Some(text) => Offer {
                        p2p_code: Some(OfferedP2pCode {
                            text: P2pCodeText(text::clean(text)),
                            valid_ms: valid_ms(&value),
                            issued_at_ms: issued_at_ms(&value),
                        }),
                        ..Offer::default()
                    },
                    // An older daemon ignores `p2p_code` and makes a short
                    // code, which stays valid; shown, it is not wasted.
                    None => Offer {
                        no_p2p_code: Some(NoP2pCode::OldDaemon),
                        short: value
                            .get("code")
                            .and_then(Value::as_str)
                            .map(|code| Short::Code {
                                code: text::clean(code),
                                valid_ms: valid_ms(&value),
                                since: 0,
                                issued_at_ms: issued_at_ms(&value),
                            }),
                        ..Offer::default()
                    },
                })
            }
            // An old daemon makes a short code for the request, and wrong
            // ones pause it.
            Err(crate::ApiError::Rpc(error)) if error.code == "pairing_paused" => {
                PairState::Offer(Offer {
                    no_p2p_code: Some(NoP2pCode::OldDaemon),
                    ..Offer::default()
                })
            }
            Err(crate::ApiError::Rpc(error))
                if matches!(
                    error.code.as_str(),
                    "p2p_unavailable" | "not_supported_yet" | "random_failed"
                ) =>
            {
                let worded = crate::words::rpc(&error);
                let message = match error.data.get("message").and_then(Value::as_str) {
                    Some(message) => message.to_owned(),
                    None => worded.summary,
                };
                PairState::Offer(Offer {
                    no_p2p_code: Some(no_p2p_code(&error.code, &message)),
                    ..Offer::default()
                })
            }
            Err(crate::ApiError::Rpc(error)) if error.code == "connections_off" => PairState::Off {
                invalid: error.data.get("invalid").and_then(Value::as_bool) == Some(true),
            },
            Err(error) => PairState::Failed(crate::words::api(&error)),
        };
    }

    /// Milliseconds left of `total` after [`PairDialog::age`] seconds.
    pub fn left(&self, total: u64) -> u64 {
        total.saturating_sub(self.age * 1000)
    }

    /// Milliseconds left of `total` from `since` to [`PairDialog::age`].
    pub fn left_since(&self, total: u64, since: u64) -> u64 {
        total.saturating_sub(self.age.saturating_sub(since) * 1000)
    }

    /// The pairing code shown, while it has not expired.
    pub fn p2p_code(&self) -> Option<&str> {
        match &self.state {
            PairState::Offer(Offer {
                p2p_code: Some(p2p_code),
                ..
            }) if self.left(p2p_code.valid_ms) > 0 => Some(p2p_code.text.expose()),
            _ => None,
        }
    }

    /// The short pairing code shown, while it has not expired.
    pub fn short_code(&self) -> Option<&str> {
        match &self.state {
            PairState::Offer(Offer {
                short:
                    Some(Short::Code {
                        code,
                        valid_ms,
                        since,
                        ..
                    }),
                ..
            }) if self.left_since(*valid_ms, *since) > 0 => Some(code),
            _ => None,
        }
    }

    /// `s`: marks the short pairing code as asked for; true when the
    /// request should go. One request at a time, and only once the modal
    /// shows the pairing code or why there is none.
    pub fn ask_short(&mut self) -> bool {
        if self.asking() {
            return false;
        }
        let PairState::Offer(offer) = &mut self.state else {
            return false;
        };
        offer.short = Some(Short::Asking);
        true
    }

    /// Takes the answer to a request for the short pairing code. The
    /// pairing code shown stays as it is, so an error never takes its place.
    pub fn short_answered(&mut self, result: Result<Value, crate::ApiError>) {
        let since = self.age;
        let PairState::Offer(offer) = &mut self.state else {
            return;
        };
        if offer.short != Some(Short::Asking) {
            return;
        }
        offer.short = Some(match result {
            Ok(value) => match value.get("code").and_then(Value::as_str) {
                Some(code) => Short::Code {
                    code: text::clean(code),
                    valid_ms: valid_ms(&value),
                    since,
                    issued_at_ms: issued_at_ms(&value),
                },
                None => Short::Failed(Worded::local("the daemon sent no short pairing code")),
            },
            Err(crate::ApiError::Rpc(error)) if error.code == "pairing_paused" => Short::Paused {
                wait_ms: error
                    .data
                    .get("retry_after_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(10 * 60_000),
                since,
            },
            Err(error) => Short::Failed(crate::words::api(&error)),
        });
    }
}

/// `9m 58s`, `45s`: a countdown of `ms`, rounded up to the second.
pub fn countdown(ms: u64) -> String {
    let seconds = ms.div_ceil(1000);
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m {s}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Words split on spaces and quotes group them. Backslashes stay as they
    /// are, so Windows and UNC paths type as they are, except before a quote.
    #[test]
    fn commands_split_like_a_shell_line() {
        let split = |line: &str| split_command(line).expect("split");
        assert_eq!(
            split("docker exec -i acme devlanes tunnel --stdio"),
            [
                "docker", "exec", "-i", "acme", "devlanes", "tunnel", "--stdio"
            ]
        );
        assert_eq!(
            split(r#"  wsl.exe -d "Ubuntu 24.04"  devlanes 'tunnel' --stdio "#),
            [
                "wsl.exe",
                "-d",
                "Ubuntu 24.04",
                "devlanes",
                "tunnel",
                "--stdio"
            ]
        );
        assert_eq!(
            split(r#"C:\tools\box.exe \\server\share\x.exe a\ b say \"hi\" ''"#),
            [
                r"C:\tools\box.exe",
                r"\\server\share\x.exe",
                r"a\",
                "b",
                "say",
                r#""hi""#,
                ""
            ]
        );
        assert_eq!(
            split(r#""C:\Program Files\devlanes\" "say \"hi\"" "\\server\share""#),
            [
                r"C:\Program Files\devlanes\",
                r#"say "hi""#,
                r"\\server\share"
            ]
        );
        assert_eq!(split("   "), Vec::<String>::new());
        assert!(split_command("docker 'exec").is_err());
        assert!(split_command("docker \"exec").is_err());
    }

    /// The form says what is wrong in words; a box reached by a command
    /// needs a name config.yaml can hold.
    #[test]
    fn the_form_checks_what_was_typed() {
        let form = |reach, name: &str, command: &str| {
            Form {
                reach,
                name: name.into(),
                command: command.into(),
                ..Form::default()
            }
            .submit()
        };
        assert_eq!(
            form(Reach::Ssh, " me@203.0.113.4 ", ""),
            Ok(Submit::Connect("me@203.0.113.4".into()))
        );
        assert!(form(Reach::Ssh, "", "").is_err());
        assert!(form(Reach::Ssh, "-oProxyCommand=x", "").is_err());
        assert!(form(Reach::Ssh, "two words", "").is_err());
        assert_eq!(
            form(Reach::Command, "acme", "wsl.exe -d Ubuntu"),
            Ok(Submit::Save(
                "acme".into(),
                ["wsl.exe", "-d", "Ubuntu"].map(String::from).to_vec()
            ))
        );
        assert!(form(Reach::Command, "me@box", "x").is_err());
        assert!(form(Reach::Command, "acme", "  ").is_err());
        // A pairing code behind other text is still one, never an SSH host.
        let behind = format!("it:dlp1{}", "a".repeat(25));
        let mut moved = Form {
            reach: Reach::Ssh,
            name: behind,
            ..Form::default()
        };
        assert!(moved.submit().is_err());
        assert_eq!((moved.reach, moved.name.as_str()), (Reach::P2p, ""));
        // A command that carries a long token keeps what was typed.
        let token = format!("acme-run --token {}", "a".repeat(70));
        assert_eq!(
            form(Reach::Command, "acme", &token),
            Ok(Submit::Save(
                "acme".into(),
                ["acme-run", "--token", &"a".repeat(70)]
                    .map(String::from)
                    .to_vec()
            ))
        );
    }

    /// The pairing code row takes no more than twice the longest pairing code, so a huge
    /// paste that arrives as key presses stops there.
    #[test]
    fn the_p2p_code_row_stops_at_its_limit() {
        let mut dialog = ConnectDialog::new();
        dialog.form.p2p_code = P2pCodeText("a".repeat(P2P_CODE_ROW_MAX));
        dialog.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(dialog.form.p2p_code.0.len(), P2P_CODE_ROW_MAX);
        assert!(
            dialog
                .form
                .p2p_code_note()
                .is_some_and(|note| note.starts_with("This is longer than any pairing code."))
        );
    }

    /// `p` waits a second after an answer before it asks again.
    #[test]
    fn p_waits_after_an_answer() {
        let at = web_time::Instant::now();
        let mut dialog = PairDialog::loading();
        assert!(!dialog.too_soon(at));
        dialog.answered_at = Some(at);
        assert!(dialog.too_soon(at + std::time::Duration::from_millis(900)));
        assert!(!dialog.too_soon(at + PAIR_AGAIN_AFTER));
    }

    /// A command already in the config is asked about before it is replaced,
    /// the same command just connects, a box with a link keeps its command
    /// until it is disconnected, and an SSH name with a command says so.
    #[test]
    fn the_form_checks_the_config_and_live_boxes() {
        let docker = ["docker", "exec", "-i", "acme"].map(String::from).to_vec();
        let mut form = Form {
            reach: Reach::Command,
            name: "acme".into(),
            command: "wsl.exe -d Ubuntu".into(),
            known: BTreeMap::from([("acme".to_owned(), docker.clone())]),
            ..Form::default()
        };
        let asked = form.submit().expect_err("asks first");
        assert!(
            asked.contains("already runs docker exec -i acme"),
            "{asked}"
        );
        assert!(
            asked.contains("Press enter again to replace it."),
            "{asked}"
        );
        assert!(matches!(form.submit(), Ok(Submit::Save(..))));
        form.command = "docker exec -i acme".into();
        assert_eq!(form.submit(), Ok(Submit::Connect("acme".into())));
        form.command = "wsl.exe -d Ubuntu".into();
        form.live = vec!["acme".into()];
        let live = form.submit().expect_err("connected");
        assert!(
            live.contains("Press d on it to disconnect it first."),
            "{live}"
        );
        form.reach = Reach::Ssh;
        assert_eq!(form.configured(), Some(&docker));
    }

    /// Tab goes through the rows, space switches how the box is reached,
    /// letters go to the field with the focus and Enter sends the form.
    #[test]
    fn form_keys() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut dialog = ConnectDialog::new();
        assert_eq!(dialog.form.field, Field::P2pCode);
        dialog.key(key(KeyCode::BackTab));
        assert_eq!(dialog.form.field, Field::Reach);
        dialog.key(key(KeyCode::Left));
        assert_eq!(dialog.form.reach, Reach::Command);
        dialog.key(key(KeyCode::Tab));
        for c in "acme".chars() {
            dialog.key(key(KeyCode::Char(c)));
        }
        dialog.key(key(KeyCode::Tab));
        assert_eq!(dialog.form.field, Field::Command);
        dialog.paste("wsl.exe -d Ubuntu\n");
        assert_eq!(dialog.form.command, "wsl.exe -d Ubuntu");
        let sent = dialog.key(key(KeyCode::Enter));
        assert_eq!(
            sent,
            Action::Save(["wsl.exe", "-d", "Ubuntu"].map(String::from).to_vec())
        );
        assert_eq!(dialog.host, "acme");
        // Esc does nothing while the command is saved.
        dialog.step = Step::Saving;
        assert_eq!(dialog.key(key(KeyCode::Esc)), Action::Stay);
        dialog.step = Step::Form;
        assert_eq!(dialog.key(key(KeyCode::Esc)), Action::Close);
    }

    /// A question becomes the prompt step with its lines, its answer ends in
    /// a newline and stays out of debug output; a notice is kept and
    /// answered at once.
    #[test]
    fn prompts_and_notices() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut dialog = ConnectDialog::following("hetzner");
        let notice =
            json!({"kind": "notify", "prompt": "Warning: added the host key", "stream_id": 3});
        assert_eq!(dialog.prompt(&notice), Some(3));
        assert_eq!(dialog.link.notes, ["Warning: added the host key"]);
        assert_eq!(dialog.step, Step::Waiting);
        let host_key = json!({"kind": "confirm", "stream_id": 5,
            "prompt": "The authenticity of host 'hetzner' can't be established.\nAre you sure (yes/no)? "});
        assert_eq!(dialog.prompt(&host_key), None);
        assert!(matches!(&dialog.step, Step::Prompt(p) if p.text.len() == 2));
        let secret = json!({"kind": "secret", "prompt": "Enter passphrase:", "stream_id": 4});
        assert_eq!(dialog.prompt(&secret), None);
        dialog.key(key(KeyCode::Char('h')));
        dialog.key(key(KeyCode::Char('i')));
        // A pairing code pasted by mistake never joins a passphrase.
        dialog.paste(&format!("dlp1{}", "a".repeat(70)));
        assert!(matches!(&dialog.step, Step::Prompt(p) if p.masked() && p.input == "hi"));
        assert!(!format!("{:?}", dialog.step).contains("hi\""));
        let answer = dialog.key(key(KeyCode::Enter));
        assert_eq!(
            answer,
            Action::Answer {
                stream_id: 4,
                answer: Answer("hi\n".into())
            }
        );
        assert!(!format!("{answer:?}").contains("hi"), "{answer:?}");
    }

    /// A name with a suffix says which name an earlier pairing
    /// holds and how to forget it; without the field, from an older daemon
    /// or for a free name, nothing more is said.
    #[test]
    fn a_suffixed_name_says_which_pairing_holds_it() {
        let paired = |extra: Value| {
            let mut data = json!({"name": "acme-2", "kept": false, "name_ignored": false});
            if let (Some(data), Some(extra)) = (data.as_object_mut(), extra.as_object()) {
                data.extend(extra.clone());
            }
            Paired::of(&json!({"paired": data})).expect("paired")
        };
        let held = paired(json!({"held_by_pairing": "acme"}));
        assert_eq!(
            held.words(),
            "Paired. This machine keeps the box as acme-2."
        );
        assert_eq!(
            held.held_words().as_deref(),
            Some(
                "acme is kept by an earlier pairing. If that was this box before its key \
                 changed, select acme in the Boxes view and press f to forget it. This box \
                 stays acme-2. To have it as acme, forget acme-2 too and pair again with a \
                 new pairing code."
            )
        );
        // The holder's spelling names the holder; the name to get back is
        // this pairing's own, without the suffix.
        let other_case = paired(json!({"held_by_pairing": "Acme"}));
        assert_eq!(
            other_case.held_words().as_deref(),
            Some(
                "Acme is kept by an earlier pairing. If that was this box before its key \
                 changed, select Acme in the Boxes view and press f to forget it. This box \
                 stays acme-2. To have it as acme, forget acme-2 too and pair again with a \
                 new pairing code."
            )
        );
        // Without the daemon's suffix, the holder's spelling is the one.
        let unsuffixed = Paired::of(&json!({"paired": {"name": "studio",
            "held_by_pairing": "Acme"}}))
        .expect("paired");
        assert!(
            unsuffixed
                .held_words()
                .is_some_and(|words| words.contains("To have it as Acme,")),
            "{unsuffixed:?}"
        );
        for absent in [json!({}), json!({"held_by_pairing": null})] {
            assert_eq!(paired(absent).held_words(), None);
        }
    }

    /// A state of the attempt that asked keeps the question open; a state of
    /// another attempt, or one that is not connecting, takes it away.
    #[test]
    fn late_states_keep_the_question() {
        let mut dialog = ConnectDialog::following("hetzner");
        let state = |state: &str, attempt: u64| json!({"host": "hetzner", "state": state, "attempt": attempt});
        dialog.state(&state("connecting", 1));
        dialog.prompt(&json!({"kind": "secret", "prompt": "Password:", "stream_id": 4}));
        dialog.state(&state("connecting", 1));
        assert!(matches!(dialog.step, Step::Prompt(_)), "the same attempt");
        dialog.state(&state("connecting", 2));
        assert_eq!(dialog.step, Step::Waiting, "another attempt");
        dialog.prompt(&json!({"kind": "secret", "prompt": "Password:", "stream_id": 5}));
        dialog.state(&json!({"host": "hetzner", "state": "reconnecting", "retry_in_ms": 500}));
        assert_eq!(dialog.step, Step::Waiting, "the attempt ended");
    }

    /// The pairing modal shows one pairing code and counts it down from its
    /// arrival. The short pairing code comes from a second request, counts
    /// down from its own arrival and leaves the pairing code as it is.
    #[test]
    fn pairing_states() {
        let rpc = |code: &str, data: Value| {
            Err(crate::ApiError::Rpc(devlanes_proto::RpcError::new(
                code, data, 1,
            )))
        };
        let mut dialog = PairDialog::loading();
        assert!(!dialog.ask_short(), "nothing to ask beside yet");
        dialog.answered(Ok(json!({
            "p2p_code": "dlp1abc",
            "expires_at_ms": 1_793_000_600_000_u64,
            "valid_ms": devlanes_proto::remote::PAIRING_CODE_TTL_MS,
        })));
        dialog.age = 2;
        assert_eq!(countdown(dialog.left(600_000)), "9m 58s");
        assert_eq!(dialog.p2p_code(), Some("dlp1abc"));
        assert!(dialog.ask_short());
        assert!(!dialog.ask_short(), "one request at a time");
        dialog.age = 30;
        dialog.short_answered(Ok(json!({"code": "K7QM-3XWD", "valid_ms": 600_000})));
        assert_eq!(dialog.short_code(), Some("K7QM-3XWD"));
        dialog.age = 600;
        assert_eq!(dialog.p2p_code(), None, "an expired code is not offered");
        assert_eq!(dialog.short_code(), Some("K7QM-3XWD"), "it came later");

        // Wrong short codes pause them; the pairing code stays.
        let mut dialog = PairDialog::loading();
        dialog.answered(Ok(json!({"p2p_code": "dlp1abc", "valid_ms": 600_000})));
        dialog.ask_short();
        dialog.short_answered(rpc("pairing_paused", json!({"retry_after_ms": 252_000})));
        assert_eq!(dialog.p2p_code(), Some("dlp1abc"));
        assert!(matches!(
            &dialog.state,
            PairState::Offer(Offer {
                short: Some(Short::Paused {
                    wait_ms: 252_000,
                    since: 0
                }),
                ..
            })
        ));

        // No pairing code: the modal says why and still takes `s`.
        let no_code = |result| {
            let mut dialog = PairDialog::loading();
            dialog.answered(result);
            let reason = match &dialog.state {
                PairState::Offer(offer) => offer.no_p2p_code.clone(),
                _ => None,
            };
            (reason, dialog.ask_short())
        };
        // A daemon older than this devlanes ignores `p2p_code` and answers
        // a short code, which shows as the short pairing code it is.
        for old in [
            Ok(json!({"code": "K7QM-3XWD", "valid_ms": 600_000})),
            rpc("pairing_paused", json!({"retry_after_ms": 252_000})),
        ] {
            assert_eq!(no_code(old), (Some(NoP2pCode::OldDaemon), true));
        }
        let mut old = PairDialog::loading();
        old.answered(Ok(json!({"code": "K7QM-3XWD", "valid_ms": 600_000})));
        assert_eq!(
            (old.p2p_code(), old.short_code()),
            (None, Some("K7QM-3XWD"))
        );
        assert_eq!(
            no_code(rpc(
                "p2p_unavailable",
                json!({"message": "this machine cannot read the clients paired with it peer to \
                                   peer, so it hands out no pairing code; run `devlanes daemon \
                                   restart` once the state database is readable"})
            )),
            (
                Some(NoP2pCode::NeedsRestart {
                    reason: "this machine cannot read the clients paired with it peer to peer"
                        .into(),
                    when: " once the state database is readable".into(),
                }),
                true
            )
        );
        assert_eq!(
            no_code(rpc(
                "not_supported_yet",
                json!({"feature": "peer-to-peer pairing"})
            )),
            (
                Some(NoP2pCode::Failed {
                    code: "not_supported_yet".into(),
                    message: "this devlanes does not support peer-to-peer pairing yet".into(),
                }),
                true
            )
        );
        let mut dialog = PairDialog::loading();
        dialog.answered(rpc("connections_off", json!({"invalid": false})));
        assert_eq!(dialog.state, PairState::Off { invalid: false });
        assert!(!dialog.ask_short());
        assert_eq!(countdown(45_000), "45s");
        assert_eq!(countdown(120_000), "2m");
        assert_eq!(next_try(Some(4_000), 0), "next try in 4s");
        assert_eq!(next_try(Some(4_000), 5), "trying again now");
    }
}
