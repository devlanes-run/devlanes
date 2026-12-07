//! Connecting, signing in, pairing and disconnecting from the boxes view:
//! the always-shown `Boxes` button, the new connection form, the prompts of
//! an attached `connect`, the pairing code modal and a command box written
//! to config.yaml.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use devlanes_cli::sponsor;
use devlanes_proto::{
    Event, RpcError,
    remote::{PAIRING_CODE_TTL_MS, PROMPT_EVENT, STATE_EVENT},
};
use devlanes_tui::{
    ApiError, DaemonApi,
    app::{App, BoxPart, Dialog, Effect, Msg, View},
    connect::{PairState, Step},
    settings::Request,
};
use ratatui::style::Modifier;
use serde_json::{Value, json};

use crate::daemon::{Step as Script, presses, run_keys, shifted};
use crate::errors::{assert_clean, key, render, row, screen};
use crate::fake::{FakeApi, mixed_lanes};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The boxes view with `hosts` as `host.list` items and no clients.
async fn boxes_app(width: u16, height: u16, hosts: Value) -> App {
    let api = FakeApi::with_lanes(mixed_lanes());
    let mut app = App::new(width, height);
    app.update(Msg::Status(api.status().await));
    app.update(Msg::Subscribed(Ok(Vec::new())));
    app.update(shifted('B'));
    app.update(Msg::Boxes(Ok(json!({"items": hosts}))));
    app.update(Msg::Clients(Ok(json!({"items": [], "now_ms": 0}))));
    app
}

/// `remote.pair`'s reply under `key`, built as the daemon's `pair_method`
/// builds it.
fn reply(key: &str, code: &str) -> Value {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        });
    json!({
        key: code,
        "expires_at_ms": now.saturating_add(PAIRING_CODE_TTL_MS),
        "valid_ms": PAIRING_CODE_TTL_MS,
    })
}

/// `remote.pair`'s reply to a request with `p2p_code`.
pub fn pair_reply(p2p_code: &str) -> Value {
    reply("p2p_code", p2p_code)
}

/// `remote.pair`'s reply to a request without params.
pub fn short_reply(code: &str) -> Value {
    reply("code", code)
}

/// The keys from a new form, which opens on the pairing code row, to the name row
/// of SSH name.
fn ssh_keys() -> Vec<Msg> {
    vec![
        Msg::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
        key(KeyCode::Char(' ')),
        key(KeyCode::Tab),
    ]
}

/// `n`, then over SSH at "Reach", with the name row taking keys.
fn new_ssh_box(app: &mut App) -> Vec<Effect> {
    let effects = app.update(key(KeyCode::Char('n')));
    for msg in ssh_keys() {
        app.update(msg);
    }
    effects
}

/// Types `text` one key at a time.
fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.update(key(KeyCode::Char(c)));
    }
}

/// An event of the attached `connect` `generation`.
fn connect_event(generation: u64, name: &str, data: Value) -> Msg {
    Msg::ConnectEvent {
        generation,
        event: Event {
            seq: 0,
            event: name.into(),
            data,
        },
    }
}

/// The `connect` that `effects` open: its generation and box.
fn opened(effects: &[Effect]) -> Option<(u64, String)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Connect { generation, host } => Some((*generation, host.clone())),
        _ => None,
    })
}

/// The step of the open connect modal.
fn step(app: &App) -> Option<&Step> {
    match &app.dialog {
        Some(Dialog::Connect(dialog)) => Some(&dialog.step),
        _ => None,
    }
}

/// A left click at `(column, row)`.
fn click(column: u16, row: u16) -> Msg {
    Msg::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

/// The open pairing modal's generation, 0 without one.
fn pair_generation(app: &App) -> u64 {
    match &app.dialog {
        Some(Dialog::Pair(dialog)) => dialog.generation,
        _ => 0,
    }
}

/// The answer to the open pairing modal's `remote.pair`.
fn paired(app: &App, result: Result<Value, ApiError>) -> Msg {
    Msg::Paired {
        generation: pair_generation(app),
        result,
    }
}

/// Moves the app's clock past the wait after a pairing answer.
fn after_a_while(app: &mut App) {
    app.clock = Some(app.now() + devlanes_tui::connect::PAIR_AGAIN_AFTER);
}

/// The notice's text, empty without one.
fn notice(app: &App) -> String {
    app.notice
        .as_ref()
        .map(|n| n.text.clone())
        .unwrap_or_default()
}

/// The view buttons are always there, before any box is known: in full
/// while they fit, then Monitor, Daemon and last Boxes drop to their key
/// letter.
#[tokio::test]
async fn the_header_always_shows_boxes() -> TestResult {
    let api = FakeApi::with_lanes(mixed_lanes());
    let mut app = App::new(120, 40);
    app.update(Msg::Status(api.status().await));
    assert!(app.boxes.hosts.is_empty());
    for (width, buttons) in [
        (120, "Monitor  Daemon  Boxes"),
        (80, "Monitor  Daemon  Boxes"),
        (62, "  M  Daemon  Boxes"),
        (57, "  M  D  Boxes"),
        (50, "  M  D  B"),
    ] {
        app.update(Msg::Resize(width, 24));
        let header = row(&render(&app)?, 0);
        assert!(header.trim_end().ends_with(buttons), "{width}: {header}");
    }
    Ok(())
}

/// A real pairing code, `dlp1` and 98 base32 letters and digits.
pub fn test_p2p_code() -> String {
    devlanes_transport::P2pCode {
        addr: devlanes_transport::PeerAddr {
            id: devlanes_transport::PeerId([7; 32]),
            relay: Some("https://relay.example.invalid".into()),
            direct: vec![std::net::SocketAddr::from(([192, 0, 2, 4], 4242))],
        },
        secret: devlanes_transport::P2pCodeSecret([9; 16]),
        ephemeral: false,
    }
    .encode()
}

/// The pairing code the connect form sends, with the name: `None` when nothing
/// was sent.
fn sent_p2p_code(effects: &[Effect]) -> Option<(String, Option<String>)> {
    effects.iter().find_map(|effect| match effect {
        Effect::ConnectP2pCode { p2p_code, name, .. } => {
            Some((p2p_code.expose().to_owned(), name.clone()))
        }
        _ => None,
    })
}

/// The form opens on the pairing code row. A pairing code copied from a
/// wrapped terminal or from Markdown is sent whole, without the line
/// breaks, spaces, quotes and backticks around and inside it, with the name
/// when one was typed; once sent it is no longer on screen. One cut short or
/// that is not a pairing code is refused without being repeated.
#[tokio::test]
async fn the_form_sends_a_pasted_p2p_code() -> TestResult {
    let p2p_code = test_p2p_code();
    let (head, tail) = p2p_code.split_at(50);
    let pasted = format!(" `{head}\n  {tail}`\n");
    for (name, sent_name) in [("", None), ("acme", Some("acme"))] {
        let mut app = boxes_app(100, 30, json!([])).await;
        app.update(key(KeyCode::Char('n')));
        app.update(Msg::Paste(pasted.clone()));
        let text = screen(&render(&app)?);
        assert!(text.contains("dlp1… "), "{text}");
        assert!(!text.contains(&p2p_code[..20]), "{text}");
        app.update(key(KeyCode::Tab));
        type_text(&mut app, name);
        let effects = app.update(key(KeyCode::Enter));
        assert_eq!(
            sent_p2p_code(&effects),
            Some((p2p_code.clone(), sent_name.map(str::to_owned))),
            "{effects:?}"
        );
        assert!(opened(&effects).is_none(), "{effects:?}");
        let text = screen(&render(&app)?);
        assert!(text.contains("pairing with the box…"), "{text}");
        assert!(!text.contains("dlp1"), "{text}");
    }
    let cut = &p2p_code[..50];
    let other = if p2p_code.ends_with('a') { 'b' } else { 'a' };
    let changed = format!("{}{other}", &p2p_code[..p2p_code.len() - 1]);
    for (typed, refusal) in [
        (cut, "This pairing code is incomplete or damaged."),
        (
            changed.as_str(),
            "This pairing code is incomplete or damaged.",
        ),
        (
            "dlp1box",
            "This starts like a pairing code but is too short.",
        ),
    ] {
        let mut app = boxes_app(100, 30, json!([])).await;
        app.update(key(KeyCode::Char('n')));
        type_text(&mut app, typed);
        let effects = app.update(key(KeyCode::Enter));
        assert_eq!(sent_p2p_code(&effects), None, "{effects:?}");
        let text = screen(&render(&app)?);
        assert!(text.contains(refusal), "{text}");
        assert!(
            !text.contains(&typed[4..20.min(typed.len())]) || typed.len() < 20,
            "{text}"
        );
    }
    // A typed SSH name moves to its row, and Enter then connects over SSH.
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(key(KeyCode::Char('n')));
    type_text(&mut app, "hetzner");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(
        screen(&render(&app)?)
            .contains("That is not a pairing code. It moved to the Name row as an SSH"),
        "{}",
        screen(&render(&app)?)
    );
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(
        opened(&effects).map(|(_, host)| host).as_deref(),
        Some("hetzner")
    );
    // A name the daemon would refuse is refused here, before the pairing
    // code goes.
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(key(KeyCode::Char('n')));
    app.update(Msg::Paste(p2p_code.clone()));
    app.update(key(KeyCode::Tab));
    type_text(&mut app, "my box");
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(sent_p2p_code(&effects), None, "{effects:?}");
    assert!(screen(&render(&app)?).contains("A box name is 1 to 63 letters"));
    Ok(())
}

/// The keys of a pairing code as Windows delivers a paste: the first as a
/// key, the rest as keys of the paste. Copied with `y` it is the pairing
/// code alone, which starts with `d`; copied with the mouse from the pair
/// dialog it is three bordered lines, each line break an Enter.
fn pasted_keys(p2p_code: &str, bordered: bool) -> Vec<Msg> {
    let third = p2p_code.len() / 3;
    let text = if bordered {
        [
            &p2p_code[..third],
            &p2p_code[third..2 * third],
            &p2p_code[2 * third..],
        ]
        .map(|line| format!("│ {line} │"))
        .join("\r")
    } else {
        format!("{p2p_code}\r")
    };
    text.chars()
        .enumerate()
        .map(|(index, c)| {
            let code = if c == '\r' {
                KeyCode::Enter
            } else {
                KeyCode::Char(c)
            };
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            if index == 0 {
                Msg::Key(key)
            } else {
                Msg::PastedKey(key)
            }
        })
        .collect()
}

/// Effects that act on a box, a client or pairing, which a paste must
/// never produce.
fn acts(effects: &[Effect]) -> Vec<&Effect> {
    effects
        .iter()
        .filter(|e| {
            matches!(
                e,
                Effect::Disconnect { .. }
                    | Effect::Forget { .. }
                    | Effect::RevokeClient { .. }
                    | Effect::Pair { .. }
                    | Effect::MintShortCode { .. }
                    | Effect::Connect { .. }
                    | Effect::ConnectP2pCode { .. }
            )
        })
        .collect()
}

/// A pairing code pasted as key presses into the bare Boxes view, with a
/// connected box selected and a box paired peer to peer listed, opens at most what its
/// first letter opens, the disconnect question for `d`, and its other
/// letters (`y`, `n`, `p`, `f`, `x` and digits among them) answer nothing
/// and run no binding. The same paste into an open question confirms
/// nothing.
#[tokio::test]
async fn a_paste_as_key_presses_runs_no_bindings() -> TestResult {
    let hosts = json!([
        {"host": "hetzner", "state": "connected", "transport": "ssh"},
        {"host": "studio", "state": "failed", "transport": "p2p"},
    ]);
    let p2p_code = test_p2p_code();
    let mut app = boxes_app(100, 30, hosts.clone()).await;
    let mut effects = Vec::new();
    for msg in pasted_keys(&p2p_code, false) {
        effects.extend(app.update(msg));
    }
    assert!(acts(&effects).is_empty(), "{effects:?}");
    // The question its `d` opened closes again, and the notice says why.
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    assert_eq!(notice(&app), "to pair, press n and paste");
    assert_eq!(app.view, View::Boxes);
    // A key typed afterwards works as before.
    app.update(key(KeyCode::Char('d')));
    assert!(
        matches!(&app.dialog, Some(Dialog::Confirm { prompt, .. }) if prompt == "Disconnect hetzner?"),
        "{:?}",
        app.dialog
    );
    app.update(key(KeyCode::Char('n')));

    let mut app = boxes_app(100, 30, hosts).await;
    app.update(key(KeyCode::Char('j')));
    app.update(key(KeyCode::Char('f')));
    let mut effects = Vec::new();
    for msg in pasted_keys(&p2p_code, false) {
        effects.extend(app.update(msg));
    }
    assert!(acts(&effects).is_empty(), "{effects:?}");
    assert!(
        matches!(&app.dialog, Some(Dialog::Confirm { prompt, .. }) if prompt == "Forget studio?")
    );
    // Keys pressed one by one still answer it.
    let effects = app.update(key(KeyCode::Char('y')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Forget { host } if host == "studio")),
        "{effects:?}"
    );
    Ok(())
}

/// Where pastes arrive as keys, a question takes `y` only once it has been
/// on screen a third of a second and the key before came that long before,
/// since a paste read in pieces starts each piece with a key that reads as
/// typed: a `y` 50 ms after the `d`, `f` or `x` that opened the question
/// leaves it open, a `y` after the wait answers it. Where pastes are paste
/// events, the first `y` answers.
#[tokio::test]
async fn a_question_waits_before_it_takes_an_answer() -> TestResult {
    let hosts = json!([
        {"host": "hetzner", "state": "connected", "transport": "ssh"},
        {"host": "studio", "state": "connected", "transport": "p2p"},
    ]);
    let client = json!({"items": [{
        "id": format!("dl_cid_{}", "3f".repeat(32)), "name": "laptop", "paired": true,
        "pairings": 1, "connections": [],
    }], "now_ms": 0});
    let wait = |app: &mut App, ms: u64| {
        app.clock = Some(app.now() + std::time::Duration::from_millis(ms));
    };
    for pastes_are_keys in [true, false] {
        // The key that opens each question, after the moves that select its row.
        for (moves, opener, answered) in [
            (0, 'd', "disconnect"),
            (1, 'f', "forget"),
            (2, 'x', "revoke"),
        ] {
            let mut app = boxes_app(100, 30, hosts.clone()).await;
            app.update(Msg::Clients(Ok(client.clone())));
            app.clock = Some(app.now());
            app.paste.on = pastes_are_keys;
            for _ in 0..moves {
                app.update(key(KeyCode::Char('j')));
                wait(&mut app, 500);
            }
            app.update(key(KeyCode::Char(opener)));
            assert!(
                matches!(app.dialog, Some(Dialog::Confirm { .. })),
                "{opener}: {:?}",
                app.dialog
            );
            render(&app)?;
            wait(&mut app, 50);
            let first = app.update(key(KeyCode::Char('y')));
            let acted = |effects: &[Effect]| {
                effects.iter().any(|e| match e {
                    Effect::Disconnect { .. } => answered == "disconnect",
                    Effect::Forget { .. } => answered == "forget",
                    Effect::RevokeClient { .. } => answered == "revoke",
                    _ => false,
                })
            };
            if pastes_are_keys {
                assert!(!acted(&first), "{opener}: {first:?}");
                assert!(matches!(app.dialog, Some(Dialog::Confirm { .. })));
                wait(&mut app, 400);
                let second = app.update(key(KeyCode::Char('y')));
                assert!(acted(&second), "{opener}: {second:?}");
            } else {
                assert!(acted(&first), "{opener}: {first:?}");
            }
        }
    }
    // A question that replaces one already settled waits as long again.
    let mut app = boxes_app(100, 30, hosts).await;
    app.clock = Some(app.now());
    app.paste.on = true;
    app.update(key(KeyCode::Char('d')));
    render(&app)?;
    wait(&mut app, 500);
    app.dialog = Some(Dialog::Confirm {
        title: "forget",
        prompt: "Forget studio?".into(),
        detail: Vec::new(),
        action: "forget",
        strict: true,
        effect: Box::new(Effect::Forget {
            host: "studio".into(),
        }),
    });
    app.update(Msg::Tick);
    render(&app)?;
    let early = app.update(key(KeyCode::Char('y')));
    assert!(
        !early.iter().any(|e| matches!(e, Effect::Forget { .. })),
        "{early:?}"
    );
    wait(&mut app, 400);
    let settled = app.update(key(KeyCode::Char('y')));
    assert!(
        settled.iter().any(|e| matches!(e, Effect::Forget { .. })),
        "{settled:?}"
    );
    Ok(())
}

/// The same paste into the pairing code row is one text: its line breaks
/// are dropped instead of submitting, the row is masked and says the code
/// is whole, and only an Enter pressed afterwards sends it, once.
#[tokio::test]
async fn a_p2p_code_pasted_as_key_presses_waits_for_enter() -> TestResult {
    let p2p_code = test_p2p_code();
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(key(KeyCode::Char('n')));
    let mut effects = Vec::new();
    for msg in pasted_keys(&p2p_code, true) {
        effects.extend(app.update(msg));
    }
    assert!(acts(&effects).is_empty(), "{effects:?}");
    assert!(matches!(step(&app), Some(Step::Form)));
    let text = screen(&render(&app)?);
    // The key row says Enter pairs, so the note does not repeat it.
    assert!(!text.contains("Press enter to pair."), "{text}");
    assert!(!text.contains(&p2p_code[..20]), "{text}");
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(sent_p2p_code(&effects), Some((p2p_code.clone(), None)));

    // Half of one, as a person may press Enter on, says it is not whole.
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(key(KeyCode::Char('n')));
    let half = p2p_code.len() / 2;
    type_text(&mut app, &p2p_code[..half]);
    assert!(screen(&render(&app)?).contains("This pairing code is incomplete or damaged."));
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(sent_p2p_code(&effects), None, "{effects:?}");
    // After Enter refused it, the whole code says Enter now pairs.
    type_text(&mut app, &p2p_code[half..]);
    assert!(screen(&render(&app)?).contains("Press enter to pair."));

    let lines = [&p2p_code[..40], &p2p_code[40..80], &p2p_code[80..]];
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(key(KeyCode::Char('n')));
    let bordered: Vec<String> = lines.iter().map(|line| format!("│ {line} │")).collect();
    app.update(Msg::Paste(bordered.join("\n")));
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(sent_p2p_code(&effects), Some((p2p_code.clone(), None)));
    Ok(())
}

/// A pairing code typed into the SSH name or the command row is masked
/// there, never in the title, and Enter moves it to its row instead of
/// sending it as a host.
#[tokio::test]
async fn a_p2p_code_in_another_row_moves_to_its_row() -> TestResult {
    let p2p_code = test_p2p_code();
    for command in [false, true] {
        let mut app = boxes_app(100, 30, json!([])).await;
        new_ssh_box(&mut app);
        if command {
            type_text(&mut app, "acme");
            app.update(Msg::Key(KeyEvent::new(
                KeyCode::BackTab,
                KeyModifiers::SHIFT,
            )));
            app.update(key(KeyCode::Char(' ')));
            app.update(key(KeyCode::Tab));
            app.update(key(KeyCode::Tab));
        }
        type_text(&mut app, &p2p_code);
        let text = screen(&render(&app)?);
        assert!(!text.contains(&p2p_code[..20]), "{text}");
        let effects = app.update(key(KeyCode::Enter));
        assert!(opened(&effects).is_none(), "{effects:?}");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::SaveBoxCommand { .. })),
            "{effects:?}"
        );
        let text = screen(&render(&app)?);
        assert!(text.contains("It moved to the Code row."), "{text}");
        assert!(!text.contains(&p2p_code[..20]), "{text}");
        let effects = app.update(key(KeyCode::Enter));
        let name = command.then(|| "acme".to_owned());
        assert_eq!(sent_p2p_code(&effects), Some((p2p_code.clone(), name)));
    }
    Ok(())
}

/// A pairing code pasted on the Name row of a box reached over SSH goes to its row, so it is
/// never shown or sent as a host; the first state names the box, and the
/// notice says which name this machine keeps it under.
#[tokio::test]
async fn a_pairing_names_the_box_from_its_first_state() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    app.update(Msg::Paste(test_p2p_code()));
    match &app.dialog {
        Some(Dialog::Connect(dialog)) => assert!(dialog.form.name.is_empty()),
        other => return Err(format!("no form: {other:?}").into()),
    }
    let effects = app.update(key(KeyCode::Enter));
    let generation = effects
        .iter()
        .find_map(|e| match e {
            Effect::ConnectP2pCode { generation, .. } => Some(*generation),
            _ => None,
        })
        .ok_or("no pairing")?;
    let paired = json!({"name": "acme", "kept": true, "name_ignored": false});
    app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": "acme", "state": "connecting", "attempt": 1, "paired": paired}),
    ));
    let text = screen(&render(&app)?);
    assert!(text.contains("connect acme"), "{text}");
    assert!(
        text.contains("paired with the box before and keeps its name"),
        "{text}"
    );
    app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": "acme", "state": "connected"}),
    ));
    // The pairing ends in the sponsor notice; the notice keeps what it does not say.
    assert_eq!(step(&app), Some(&Step::Connected));
    assert_eq!(
        notice(&app),
        "connected to acme, its name from an earlier pairing"
    );
    app.update(key(KeyCode::Enter));
    assert!(app.dialog.is_none());

    // A pairing that fails goes back to the form for the pairing code again.
    app.update(key(KeyCode::Char('n')));
    app.update(Msg::Paste(test_p2p_code()));
    let effects = app.update(key(KeyCode::Enter));
    let generation = effects
        .iter()
        .find_map(|e| match e {
            Effect::ConnectP2pCode { generation, .. } => Some(*generation),
            _ => None,
        })
        .ok_or("no pairing")?;
    app.update(Msg::ConnectDone {
        generation,
        result: Err(ApiError::Rpc(RpcError::new(
            "remote_failed",
            json!({"host": "p2p:1a2b3c4d", "pairing": true,
                   "message": "the box in the pairing code did not answer. Check that its devlanes daemon is running"}),
            4,
        ))),
    });
    let text = screen(&render(&app)?);
    assert!(
        text.contains("the box in the pairing code did not answer."),
        "{text}"
    );
    assert!(text.contains("paste again"), "{text}");
    app.update(key(KeyCode::Enter));
    assert!(matches!(step(&app), Some(Step::Form)));
    Ok(())
}

/// `n` opens the form; a name is an SSH destination, so Enter connects at
/// once, writes nothing and follows the link.
#[tokio::test]
async fn a_new_ssh_box_connects_by_its_name() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    assert!(matches!(step(&app), Some(Step::Form)));
    let effects = app.update(key(KeyCode::Enter));
    assert!(opened(&effects).is_none(), "{effects:?}");
    assert!(screen(&render(&app)?).contains("Type the box's name."));
    // A placeholder is dim and slanted, typed text is neither.
    let style_of = |buffer: &ratatui::buffer::Buffer, needle: &str| {
        (0..buffer.area.height).find_map(|y| {
            let line = row(buffer, y);
            let at = line.find(needle)?;
            let x = u16::try_from(line[..at].chars().count()).ok()?;
            Some(buffer[(x, y)].style())
        })
    };
    let hint = style_of(&render(&app)?, "hetzner or me@").ok_or("no placeholder")?;
    assert!(
        hint.add_modifier.contains(Modifier::DIM | Modifier::ITALIC),
        "{hint:?}"
    );
    type_text(&mut app, "hetzner");
    let buffer = render(&app)?;
    assert_clean(&buffer, "the form");
    let typed = style_of(&buffer, "hetzner▏").ok_or("no typed name")?;
    assert!(
        !typed
            .add_modifier
            .intersects(Modifier::DIM | Modifier::ITALIC),
        "{typed:?}"
    );
    let text = screen(&buffer);
    assert!(text.contains("connect a box"), "{text}");
    assert!(
        text.contains("devlanes runs ssh hetzner, so your SSH config applies."),
        "{text}"
    );
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(
        opened(&effects).map(|(_, host)| host).as_deref(),
        Some("hetzner")
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::SaveBoxCommand { .. })),
        "{effects:?}"
    );
    assert!(matches!(step(&app), Some(Step::Waiting)));
    assert!(screen(&render(&app)?).contains("connecting…"));
    Ok(())
}

/// The attached `connect` asks for a short pairing code, then ssh asks for a
/// passphrase, shown masked; each answer goes back on its stream, and once
/// the link connects the modal closes and lets the `connect` go.
#[tokio::test]
async fn prompts_are_answered_in_the_modal() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    type_text(&mut app, "hetzner");
    let (generation, _) = opened(&app.update(key(KeyCode::Enter))).ok_or("no connect")?;
    app.update(connect_event(
        generation,
        PROMPT_EVENT,
        json!({"host": "hetzner", "kind": "code", "stream_id": 3,
               "prompt": "short pairing code from `devlanes daemon pair --short` on the box:"}),
    ));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("hetzner needs a short pairing code."),
        "{text}"
    );
    assert!(
        text.contains("On hetzner, press p, then s, in its Boxes view."),
        "{text}"
    );
    assert!(
        text.contains("Or run devlanes daemon pair --short there."),
        "{text}"
    );
    assert!(!text.contains('`'), "{text}");
    type_text(&mut app, "K7QM-3XWD");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects.iter().any(|e| matches!(e,
            Effect::ConnectAnswer { stream_id: 3, answer } if answer.0 == "K7QM-3XWD\n")),
        "{effects:?}"
    );
    assert!(matches!(step(&app), Some(Step::Waiting)));

    app.update(connect_event(
        generation,
        PROMPT_EVENT,
        json!({"host": "hetzner", "kind": "secret", "stream_id": 4,
               "prompt": "Enter passphrase for key '/home/acme/.ssh/id_ed25519': "}),
    ));
    type_text(&mut app, "hunter2");
    let buffer = render(&app)?;
    assert_clean(&buffer, "a secret prompt");
    let text = screen(&buffer);
    assert!(text.contains("Enter passphrase for key"), "{text}");
    assert!(text.contains("•••••••"), "{text}");
    assert!(!text.contains("hunter2"), "the answer is masked:\n{text}");
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects.iter().any(|e| matches!(e,
            Effect::ConnectAnswer { stream_id: 4, answer } if answer.0 == "hunter2\n")),
        "{effects:?}"
    );

    // A notice is answered at once and shown while waiting.
    let effects = app.update(connect_event(
        generation,
        PROMPT_EVENT,
        json!({"host": "hetzner", "kind": "notify", "stream_id": 5,
               "prompt": "Warning: Permanently added 'hetzner' to the list of known hosts."}),
    ));
    assert!(
        effects.iter().any(|e| matches!(e,
            Effect::ConnectAnswer { stream_id: 5, answer } if answer.0 == "\n")),
        "{effects:?}"
    );
    assert!(screen(&render(&app)?).contains("Permanently added"));

    let effects = app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": "hetzner", "state": "connected"}),
    ));
    assert!(app.dialog.is_none());
    assert!(
        effects.iter().any(|e| matches!(e, Effect::ConnectDetach)),
        "{effects:?}"
    );
    assert_eq!(notice(&app), "connected to hetzner");
    Ok(())
}

/// Esc detaches: the attempt stays in the daemon, the notice says so, and
/// what the old `connect` sends later changes nothing. A box a CLI connect
/// turned back to retrying still shows its next try.
#[tokio::test]
async fn esc_detaches_and_leaves_the_attempt_to_the_daemon() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    type_text(&mut app, "hetzner");
    let (generation, _) = opened(&app.update(key(KeyCode::Enter))).ok_or("no connect")?;
    app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": "hetzner", "state": "reconnecting", "retry_in_ms": 4_000,
               "error": "ssh: connect to host hetzner port 22: Connection refused"}),
    ));
    let text = screen(&render(&app)?);
    assert!(text.contains("next try in 4s"), "{text}");
    assert!(text.contains("Connection refused"), "{text}");
    let effects = app.update(key(KeyCode::Esc));
    assert!(app.dialog.is_none());
    assert!(
        effects.iter().any(|e| matches!(e, Effect::ConnectDetach)),
        "{effects:?}"
    );
    assert_eq!(
        notice(&app),
        "the daemon finishes the attempt to connect hetzner"
    );
    app.update(connect_event(
        generation,
        PROMPT_EVENT,
        json!({"host": "hetzner", "kind": "secret", "stream_id": 9, "prompt": "Password:"}),
    ));
    assert!(app.dialog.is_none());
    // Esc on the form only closes it.
    app.update(key(KeyCode::Char('n')));
    let effects = app.update(key(KeyCode::Esc));
    assert!(app.dialog.is_none());
    assert!(effects.is_empty(), "{effects:?}");
    Ok(())
}

/// A box paired peer to peer that needs pairing again opens the form for a
/// new pairing code instead of dialing; `f` forgets only a box paired peer
/// to peer, and only after asking.
#[tokio::test]
async fn a_p2p_box_pairs_again_and_is_forgotten() -> TestResult {
    let hosts = json!([
        {"host": "acme", "state": "needs_pairing", "transport": "p2p"},
        {"host": "hetzner", "state": "disconnected", "transport": "ssh"},
    ]);
    let mut app = boxes_app(100, 30, hosts).await;
    let effects = app.update(key(KeyCode::Enter));
    assert!(opened(&effects).is_none(), "{effects:?}");
    assert!(matches!(step(&app), Some(Step::Form)));
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Char('f')));
    assert!(
        matches!(&app.dialog, Some(Dialog::Confirm { prompt, .. }) if prompt == "Forget acme?")
    );
    let effects = app.update(key(KeyCode::Char('y')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Forget { host } if host == "acme")),
        "{effects:?}"
    );
    app.update(key(KeyCode::Char('j')));
    let effects = app.update(key(KeyCode::Char('f')));
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(notice(&app), "f forgets boxes paired peer to peer");
    Ok(())
}

/// Enter on a box makes one attempt: when it fails, the modal ends with the
/// attempt's error and stops following it, and Enter tries again.
#[tokio::test]
async fn a_failed_attempt_ends_the_modal_with_its_error() -> TestResult {
    let hosts = json!([{"host": "devbox", "state": "disconnected", "transport": "command"}]);
    let mut app = boxes_app(100, 30, hosts).await;
    let (generation, host) = opened(&app.update(key(KeyCode::Enter))).ok_or("no connect")?;
    assert_eq!(host, "devbox");
    let effects = app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": "devbox", "state": "failed",
               "error": "docker exec exited 1: container devbox is not running"}),
    ));
    assert!(
        effects.iter().any(|e| matches!(e, Effect::ConnectDetach)),
        "{effects:?}"
    );
    assert!(matches!(step(&app), Some(Step::Failed(_))));
    let text = screen(&render(&app)?);
    assert!(text.contains("container devbox is not running"), "{text}");
    assert!(text.contains("try again"), "{text}");
    let (again, _) = opened(&app.update(key(KeyCode::Enter))).ok_or("no second connect")?;
    assert!(again > generation);
    Ok(())
}

/// A daemon older than this devlanes answers a pairing code as a request
/// without a host; the TUI says the daemon is old and how to restart it.
#[tokio::test]
async fn an_older_daemon_asks_for_a_restart_to_pair() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(key(KeyCode::Char('n')));
    app.update(Msg::Paste(test_p2p_code()));
    let effects = app.update(key(KeyCode::Enter));
    let generation = effects
        .iter()
        .find_map(|e| match e {
            Effect::ConnectP2pCode { generation, .. } => Some(*generation),
            _ => None,
        })
        .ok_or("no pairing")?;
    app.update(Msg::ConnectDone {
        generation,
        result: Err(ApiError::Rpc(RpcError::new(
            "bad_request",
            json!({"message": "missing field `host`"}),
            2,
        ))),
    });
    let text = screen(&render(&app)?);
    assert!(
        text.contains("the daemon running here is older than this devlanes."),
        "{text}"
    );
    assert!(
        text.contains("Close this, then press D, then R to restart it."),
        "{text}"
    );
    assert!(!text.contains("missing field"), "{text}");

    // A folder path with ". " in it stays on one line of the error.
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Char('n')));
    app.update(Msg::Paste(test_p2p_code()));
    let effects = app.update(key(KeyCode::Enter));
    let generation = effects
        .iter()
        .find_map(|e| match e {
            Effect::ConnectP2pCode { generation, .. } => Some(*generation),
            _ => None,
        })
        .ok_or("no second pairing")?;
    app.update(Msg::ConnectDone {
        generation,
        result: Err(ApiError::Rpc(RpcError::new(
            "box_name_taken",
            json!({"name": "acme", "taken_by": "synced_folder", "folder": "/home/j. doe/sync/acme",
                   "message": "folders synced from an earlier box named acme are in /home/j. doe/sync/acme. Move them, or choose another name with `--name`."}),
            4,
        ))),
    });
    // The line wraps after "/home/j.", but its rest stays in the bold of
    // the first sentence instead of starting a new one.
    let buffer = render(&app)?;
    let text = screen(&buffer);
    assert!(text.contains("are in /home/j."), "{text}");
    let y = (0..buffer.area.height)
        .find(|y| row(&buffer, *y).contains("doe/sync/acme."))
        .ok_or("no folder row")?;
    let line = row(&buffer, y);
    let at = line.find("doe/sync").ok_or("no folder")?;
    let x = u16::try_from(line[..at].chars().count())?;
    assert!(
        buffer[(x, y)].style().add_modifier.contains(Modifier::BOLD),
        "{text}"
    );
    Ok(())
}

/// A pairing that went through before its first attempt failed says the
/// box is kept, so the user connects again instead of asking for a new
/// pairing code.
#[tokio::test]
async fn a_paired_box_whose_attempt_failed_connects_again() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(key(KeyCode::Char('n')));
    app.update(Msg::Paste(test_p2p_code()));
    let effects = app.update(key(KeyCode::Enter));
    let generation = effects
        .iter()
        .find_map(|e| match e {
            Effect::ConnectP2pCode { generation, .. } => Some(*generation),
            _ => None,
        })
        .ok_or("no pairing")?;
    app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": "acme", "state": "connecting", "attempt": 1,
               "paired": {"name": "acme", "kept": false, "name_ignored": false}}),
    ));
    app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": "acme", "state": "failed",
               "error": "the box is not reachable (timed out)"}),
    ));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("acme is not reachable (timed out)."),
        "{text}"
    );
    assert!(
        text.contains("Paired. This machine keeps the box as acme."),
        "{text}"
    );
    // The key row says Enter tries again, and no other line says so.
    assert!(text.contains("enter try again"), "{text}");
    assert_eq!(text.matches("again").count(), 1, "{text}");
    let (_, host) = opened(&app.update(key(KeyCode::Enter))).ok_or("no connect")?;
    assert_eq!(host, "acme");
    Ok(())
}

/// A throwaway box the daemon forgot on its own announces its last state,
/// and the notice says what happened to the folders synced from it. `f`'s
/// answer for a throwaway box says the same.
#[tokio::test]
async fn a_forgotten_box_says_what_happened_to_its_folders() -> TestResult {
    let hosts = json!([{"host": "ci-7f3a", "state": "reconnecting", "transport": "p2p",
                        "ephemeral": true}]);
    let mut app = boxes_app(100, 30, hosts).await;
    for (data, said) in [
        (
            json!({"host": "ci-7f3a", "state": "stopped", "forgotten": true,
                   "removed_synced": true}),
            "forgot ci-7f3a and deleted the folders synced from it",
        ),
        (
            json!({"host": "ci-7f3a", "state": "stopped", "forgotten": true,
                   "removed_synced": false, "kept_synced": "name_held"}),
            "forgot ci-7f3a. Its synced folders stay: another box has that name.",
        ),
        (
            json!({"host": "ci-7f3a", "state": "stopped", "forgotten": true,
                   "removed_synced": false}),
            "forgot ci-7f3a",
        ),
    ] {
        app.update(Msg::Event(Event {
            seq: 1,
            event: STATE_EVENT.into(),
            data,
        }));
        assert_eq!(notice(&app), said);
    }
    app.update(Msg::Forgotten {
        host: "ci-7f3a".into(),
        result: Ok(
            json!({"disconnected": ["ci-7f3a"], "forgotten": ["ci-7f3a"],
                          "removed_synced": ["ci-7f3a"]}),
        ),
    });
    assert_eq!(
        notice(&app),
        "forgot ci-7f3a and deleted the folders synced from it"
    );
    app.update(Msg::Forgotten {
        host: "studio".into(),
        result: Ok(json!({"disconnected": ["studio"], "forgotten": ["studio"]})),
    });
    assert_eq!(notice(&app), "forgot studio");
    Ok(())
}

/// `d` on a throwaway box asks first, also when it shows disconnected, and
/// says it is forgotten with its synced folders; the notice says what the
/// daemon did with them.
#[tokio::test]
async fn d_forgets_a_throwaway_box_after_asking() -> TestResult {
    let hosts = json!([{"host": "ci-7f3a", "state": "disconnected", "transport": "p2p",
                        "ephemeral": true}]);
    let mut app = boxes_app(100, 30, hosts).await;
    app.update(key(KeyCode::Char('d')));
    match &app.dialog {
        Some(Dialog::Confirm { prompt, detail, .. }) => {
            assert_eq!(prompt, "Disconnect and forget ci-7f3a?");
            assert_eq!(
                detail,
                &[
                    "This is a throwaway box.".to_owned(),
                    "Folders synced from it are deleted here.".to_owned(),
                ]
            );
        }
        other => return Err(format!("no confirm dialog: {other:?}").into()),
    }
    let effects = app.update(key(KeyCode::Char('y')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Disconnect { host } if host == "ci-7f3a")),
        "{effects:?}"
    );
    for (answer, said) in [
        (
            json!({"disconnected": ["ci-7f3a"], "forgotten": ["ci-7f3a"],
                   "removed_synced": ["ci-7f3a"]}),
            "forgot ci-7f3a and deleted the folders synced from it",
        ),
        (
            json!({"disconnected": ["ci-7f3a"], "forgotten": ["ci-7f3a"],
                   "kept_synced": [{"host": "ci-7f3a", "reason": "name_held"}]}),
            "forgot ci-7f3a. Its synced folders stay: another box has that name.",
        ),
        (
            json!({"disconnected": ["ci-7f3a"], "forgotten": ["ci-7f3a"],
                   "kept_synced": [{"host": "ci-7f3a", "reason": "removal_failed"}]}),
            "forgot ci-7f3a. Its synced folders could not be deleted. Press D to read why in \
             the daemon log.",
        ),
        (
            json!({"disconnected": ["ci-7f3a"], "forgotten": ["ci-7f3a"],
                   "kept_synced": [{"host": "ci-7f3a", "reason": "a_later_reason"}]}),
            "forgot ci-7f3a. Its synced folders stay.",
        ),
        (
            json!({"disconnected": ["ci-7f3a"], "forgotten": ["ci-7f3a"]}),
            "forgot ci-7f3a",
        ),
    ] {
        app.update(Msg::Disconnected {
            host: "ci-7f3a".into(),
            result: Ok(answer),
        });
        assert_eq!(notice(&app), said);
    }
    Ok(())
}

/// Enter acts on the selected box by its state: a box waiting for a sign-in
/// or a pairing code opens the same flow, a connected one asks before it
/// disconnects; `d` on a box that is not connected says so.
#[tokio::test]
async fn enter_acts_on_the_box_by_its_state() -> TestResult {
    let hosts = json!([
        {"host": "hetzner", "state": "connected", "transport": "ssh"},
        {"host": "gpu", "state": "needs_pairing", "transport": "ssh"},
        {"host": "old", "state": "disconnected", "transport": "ssh"},
    ]);
    let mut app = boxes_app(100, 30, hosts).await;
    app.update(key(KeyCode::Enter));
    match &app.dialog {
        Some(Dialog::Confirm { prompt, detail, .. }) => {
            assert_eq!(prompt, "Disconnect hetzner?");
            assert_eq!(
                detail,
                &[
                    "Its ports and hostnames stop working here.".to_owned(),
                    "Its lanes keep running on the box.".to_owned()
                ]
            );
        }
        other => return Err(format!("no confirm dialog: {other:?}").into()),
    }
    assert!(
        app.update(key(KeyCode::Enter)).is_empty(),
        "enter confirms nothing"
    );
    app.update(key(KeyCode::Enter));
    let effects = app.update(key(KeyCode::Char('y')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Disconnect { host } if host == "hetzner")),
        "{effects:?}"
    );
    app.update(Msg::Disconnected {
        host: "hetzner".into(),
        result: Ok(json!({"disconnected": ["hetzner"]})),
    });
    assert_eq!(notice(&app), "disconnected hetzner");

    app.update(key(KeyCode::Char('j')));
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(
        opened(&effects).map(|(_, host)| host).as_deref(),
        Some("gpu")
    );
    assert!(matches!(step(&app), Some(Step::Waiting)));
    app.update(key(KeyCode::Esc));

    app.update(key(KeyCode::Char('j')));
    app.update(key(KeyCode::Char('d')));
    assert!(app.dialog.is_none());
    assert_eq!(notice(&app), "old is not connected");
    Ok(())
}

/// A box that turns this machine away shows its reason in plain words in
/// the modal, and Enter tries again.
#[tokio::test]
async fn a_refusal_shows_in_the_modal() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    type_text(&mut app, "hetzner");
    let (generation, _) = opened(&app.update(key(KeyCode::Enter))).ok_or("no connect")?;
    app.update(Msg::ConnectDone {
        generation,
        result: Err(ApiError::Rpc(RpcError::new(
            "remote_failed",
            json!({"host": "hetzner",
                   "message": "the box does not accept connections. Set remote.allow_connections to true there"}),
            4,
        ))),
    });
    let buffer = render(&app)?;
    assert_clean(&buffer, "a refused connection");
    let text = screen(&buffer);
    assert!(
        text.contains("hetzner does not accept connections."),
        "{text}"
    );
    assert!(
        text.contains("remote.allow_connections to true there"),
        "{text}"
    );
    let effects = app.update(key(KeyCode::Enter));
    let (again, host) = opened(&effects).ok_or("no second connect")?;
    assert_eq!(host, "hetzner");
    assert!(again > generation);
    // The old `connect`'s end is stale now.
    app.update(Msg::ConnectDone {
        generation,
        result: Err(ApiError::Rpc(RpcError::new("remote_failed", json!({}), 4))),
    });
    assert!(matches!(step(&app), Some(Step::Waiting)));
    Ok(())
}

/// The answer to the open pairing modal's request for a short pairing code.
fn short_minted(app: &App, result: Result<Value, ApiError>) -> Msg {
    Msg::ShortCodeMinted {
        generation: pair_generation(app),
        result,
    }
}

/// `p` asks for a pairing code and shows it with its countdown, `y` copies
/// it whole. `s` asks for a short pairing code, which shows below it with
/// its own countdown and the command for the other machine, in bold and
/// the attention color; `c` copies it. A pause of short codes and
/// connections being off have words of their own.
#[tokio::test]
async fn the_pairing_code_modal() -> TestResult {
    let p2p_code = test_p2p_code();
    let mut app = boxes_app(100, 40, json!([])).await;
    let effects = app.update(key(KeyCode::Char('p')));
    assert!(
        effects.iter().any(|e| matches!(e, Effect::Pair { .. })),
        "{effects:?}"
    );
    app.update(paired(&app, Ok(pair_reply(&p2p_code))));
    let buffer = render(&app)?;
    assert_clean(&buffer, "the pairing code");
    let text = screen(&buffer);
    for expected in [
        &p2p_code[..40],
        "Press n in the other machine's Boxes view and paste this code.",
        "works once, expires in 10m",
        "s short pairing code",
    ] {
        assert!(text.contains(expected), "missing {expected:?}:\n{text}");
    }
    app.update(Msg::Tick);
    app.update(Msg::Tick);
    assert!(screen(&render(&app)?).contains("expires in 9m 58s"));
    let effects = app.update(key(KeyCode::Char('y')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Copy(text) if *text == p2p_code)),
        "{effects:?}"
    );

    after_a_while(&mut app);
    let effects = app.update(key(KeyCode::Char('s')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::MintShortCode { .. })),
        "{effects:?}"
    );
    assert!(screen(&render(&app)?).contains("getting a short pairing code…"));
    app.update(short_minted(&app, Ok(short_reply("K7QM-3XWD"))));
    let buffer = render(&app)?;
    let text = screen(&buffer);
    for expected in [
        "Short pairing code: K7QM-3XWD",
        "devlanes remote connect <box> --code K7QM-3XWD",
        "c copy short   s new short",
    ] {
        assert!(text.contains(expected), "missing {expected:?}:\n{text}");
    }
    let effects = app.update(key(KeyCode::Char('c')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Copy(text) if text == "K7QM-3XWD")),
        "{effects:?}"
    );
    // At 10 minutes the pairing code is gone; the short one came two
    // seconds later and `y` copies it for those seconds.
    for _ in 0..598 {
        app.update(Msg::Tick);
    }
    let text = screen(&render(&app)?);
    assert!(
        text.contains("This pairing code expired.") && text.contains("p new code"),
        "{text}"
    );
    assert!(!text.contains(&p2p_code[..40]), "{text}");
    let effects = app.update(key(KeyCode::Char('y')));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Copy(text) if text == "K7QM-3XWD")),
        "{effects:?}"
    );
    app.update(Msg::Tick);
    app.update(Msg::Tick);
    let text = screen(&render(&app)?);
    assert!(
        text.contains("This short pairing code expired.") && text.contains("s short pairing code"),
        "{text}"
    );
    let effects = app.update(key(KeyCode::Char('y')));
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Copy(_))),
        "{effects:?}"
    );

    // Wrong short codes pause them, and the pause counts down.
    after_a_while(&mut app);
    app.update(key(KeyCode::Char('s')));
    let paused = RpcError::new(
        "pairing_paused",
        json!({"message": "the box paused pairing", "retry_after_ms": 252_000}),
        4,
    );
    app.update(short_minted(&app, Err(ApiError::Rpc(paused))));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("Short pairing codes are paused after 5 wrong codes."),
        "{text}"
    );
    assert!(text.contains("s works again in 4m 12s."), "{text}");

    // A daemon older than this devlanes answers a short code, which shows
    // as the short pairing code under the reason there is no pairing code.
    after_a_while(&mut app);
    app.update(key(KeyCode::Char('p')));
    app.update(paired(&app, Ok(short_reply("K7QM-3XWD"))));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("No pairing code: the daemon running here is older than this"),
        "{text}"
    );
    assert!(
        text.contains("Close this, then press D, then R to restart it."),
        "{text}"
    );
    assert!(text.contains("Short pairing code: K7QM-3XWD"), "{text}");

    let off = RpcError::new("connections_off", json!({"invalid": false}), 4);
    after_a_while(&mut app);
    app.update(key(KeyCode::Char('p')));
    app.update(paired(&app, Err(ApiError::Rpc(off))));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("Connections to this machine are off."),
        "{text}"
    );
    assert!(
        text.contains("Turn on remote.allow_connections to pair another machine."),
        "{text}"
    );
    app.update(key(KeyCode::Esc));
    assert!(app.dialog.is_none());
    assert_eq!(app.view, View::Boxes);
    Ok(())
}

/// The pairing modal knows when the machine it showed a code to paired: a
/// client paired peer to peer since the pairing code was issued, or with a
/// short pairing code since that was issued, by the daemon's clock. A
/// client paired before it, or since it with a short pairing code that was
/// never shown, is another machine. It stays for the sponsor notice after a
/// pairing peer to peer, and closes with a header notice otherwise.
#[tokio::test]
async fn the_pairing_modal_says_when_the_other_machine_paired() -> TestResult {
    let p2p_code = test_p2p_code();
    let mut app = boxes_app(100, 40, json!([])).await;
    app.update(key(KeyCode::Char('p')));
    let issued: u64 = 1_800_000_000_000;
    app.update(paired(
        &app,
        Ok(
            json!({"p2p_code": p2p_code, "expires_at_ms": issued + PAIRING_CODE_TTL_MS,
                  "valid_ms": PAIRING_CODE_TTL_MS}),
        ),
    ));
    let client = |name: &str, transport: Option<&str>, at: u64, connected: bool| {
        let connections = if connected {
            json!([{"address": null, "since_ms": at}])
        } else {
            json!([])
        };
        json!({"id": format!("dl_cid_{name}"), "name": name, "paired": true, "pairings": 1,
               "transport": transport, "paired_at_ms": at, "connections": connections})
    };
    let clients =
        |items: Vec<Value>| Msg::Clients(Ok(json!({"items": items, "now_ms": issued + 9_000})));
    let others = vec![
        client("desktop", Some("p2p"), issued - 1, true),
        client("ci", None, issued + 1_000, true),
    ];
    app.update(clients(others.clone()));
    let text = screen(&render(&app)?);
    assert!(text.contains(&p2p_code[..40]), "{text}");

    let mut items = others.clone();
    items.push(client("studio", Some("p2p"), issued + 2_000, false));
    app.update(clients(items));
    let text = screen(&render(&app)?);
    assert!(text.contains("studio is paired"), "{text}");
    assert!(
        !text.contains("and connected") && !text.contains(&p2p_code[..40]),
        "{text}"
    );

    let mut items = others;
    items.push(client("studio", Some("p2p"), issued + 2_000, true));
    app.update(clients(items));
    let text = screen(&render(&app)?);
    assert!(text.contains("studio is paired and connected"), "{text}");
    // A pairing peer to peer carries the sponsor notice, whose keys are the
    // only ones that do anything now.
    assert!(text.contains(sponsor::shown_url()), "{text}");
    let effects = app.update(key(KeyCode::Char('p')));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(matches!(app.dialog, Some(Dialog::Pair(_))));
    app.update(key(KeyCode::Char('j')));
    assert!(sponsor_notice_off(&app.update(key(KeyCode::Enter))));
    assert!(app.dialog.is_none() && !app.sponsor_notice);

    // Turned off, the modal closes itself, the top bar names the machine
    // and the clients list selects it.
    app.update(key(KeyCode::Char('p')));
    app.update(paired(
        &app,
        Ok(
            json!({"p2p_code": p2p_code, "expires_at_ms": issued + 5_000 + PAIRING_CODE_TTL_MS,
                  "valid_ms": PAIRING_CODE_TTL_MS}),
        ),
    ));
    let mut items = vec![client("desktop", Some("p2p"), issued - 1, true)];
    items.push(client("laptop", Some("p2p"), issued + 6_000, true));
    app.update(clients(items.clone()));
    assert!(app.dialog.is_none());
    assert_eq!(notice(&app), "laptop is paired and connected");
    assert_eq!(app.boxes.part, BoxPart::Clients);
    assert_eq!(
        app.boxes.clients.current().map(|c| c.name.as_str()),
        Some("laptop")
    );

    // A short pairing code used over SSH or through a command closes it too.
    app.update(key(KeyCode::Char('p')));
    app.update(paired(
        &app,
        Ok(
            json!({"p2p_code": p2p_code, "expires_at_ms": issued + 7_000 + PAIRING_CODE_TTL_MS,
                  "valid_ms": PAIRING_CODE_TTL_MS}),
        ),
    ));
    after_a_while(&mut app);
    app.update(key(KeyCode::Char('s')));
    app.update(short_minted(
        &app,
        Ok(
            json!({"code": "K7QM-3XWD", "expires_at_ms": issued + 8_000 + PAIRING_CODE_TTL_MS,
                  "valid_ms": PAIRING_CODE_TTL_MS}),
        ),
    ));
    items.push(client("ci", None, issued + 9_000, true));
    app.update(clients(items));
    assert!(app.dialog.is_none());
    assert_eq!(notice(&app), "ci is paired and connected");
    assert_eq!(
        app.boxes.clients.current().map(|c| c.name.as_str()),
        Some("ci")
    );
    Ok(())
}

/// A machine paired before the modal opened that pairs again with the
/// pairing code shown is the one that used it, as a first pairing is: the
/// modal stays for the sponsor notice, and with the notice off it closes,
/// the top bar names the machine and the clients list selects it. An older
/// daemon reports only its first pairing, so the modal keeps the code, and
/// so it does for a pairing again with a short pairing code it never showed.
#[tokio::test]
async fn the_pairing_modal_sees_a_known_machine_pair_again() -> TestResult {
    let p2p_code = test_p2p_code();
    let mut app = boxes_app(100, 40, json!([])).await;
    app.update(key(KeyCode::Char('p')));
    let issued: u64 = 1_800_000_000_000;
    app.update(paired(
        &app,
        Ok(
            json!({"p2p_code": p2p_code, "expires_at_ms": issued + PAIRING_CODE_TTL_MS,
                  "valid_ms": PAIRING_CODE_TTL_MS}),
        ),
    ));
    // Another machine, listed first, so the selection has to move.
    let desktop = json!({"id": "dl_cid_desktop", "name": "desktop", "paired": true,
                         "pairings": 1, "paired_at_ms": issued - 1, "connections": []});
    let studio = |newest: Value| {
        let mut item = json!({"id": "dl_cid_studio", "name": "studio", "paired": true,
                              "pairings": 2, "transport": "p2p",
                              "paired_at_ms": issued - 86_400_000,
                              "connections": [{"address": null, "since_ms": issued + 2_000}]});
        if let (Some(item), Some(newest)) = (item.as_object_mut(), newest.as_object()) {
            item.extend(newest.clone());
        }
        Msg::Clients(Ok(
            json!({"items": [desktop.clone(), item], "now_ms": issued + 9_000}),
        ))
    };
    for newest in [json!({}), json!({"last_paired_at_ms": issued + 2_000})] {
        app.update(studio(newest.clone()));
        let text = screen(&render(&app)?);
        assert!(text.contains(&p2p_code[..40]), "{newest}: {text}");
        assert!(!text.contains("studio is paired"), "{newest}: {text}");
    }
    app.update(studio(json!({"last_paired_at_ms": issued + 2_000,
                              "last_paired_transport": "p2p"})));
    let text = screen(&render(&app)?);
    assert!(text.contains("studio is paired and connected"), "{text}");
    assert!(text.contains(sponsor::shown_url()), "{text}");
    app.update(key(KeyCode::Char('j')));
    assert!(sponsor_notice_off(&app.update(key(KeyCode::Enter))));

    // With the notice off, studio pairing again closes the modal.
    app.update(key(KeyCode::Char('p')));
    app.update(paired(
        &app,
        Ok(
            json!({"p2p_code": p2p_code, "expires_at_ms": issued + 5_000 + PAIRING_CODE_TTL_MS,
                  "valid_ms": PAIRING_CODE_TTL_MS}),
        ),
    ));
    app.update(studio(json!({"last_paired_at_ms": issued + 6_000,
                              "last_paired_transport": "p2p"})));
    assert!(app.dialog.is_none());
    assert_eq!(notice(&app), "studio is paired and connected");
    assert_eq!(app.boxes.part, BoxPart::Clients);
    assert_eq!(
        app.boxes.clients.current().map(|c| c.name.as_str()),
        Some("studio")
    );
    Ok(())
}

/// Whether `effects` turn `remote.sponsor_notice` off in the user config.
fn sponsor_notice_off(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| {
        matches!(effect, Effect::Settings(Request::Save { changes })
            if changes == &[("remote.sponsor_notice".to_owned(), Some(json!(false)))])
    })
}

/// The machine that pairs with a pairing code ends its connect form in the
/// sponsor notice once the link is up: `s` and `d` open the repository and
/// its sponsor dialog, and so does a click on the address. Enter on the
/// selected "close" closes it; only "don't show this again", one row down,
/// turns the sponsor notice off. A connect to a box reached over SSH closes
/// with a header notice.
#[tokio::test]
async fn a_pairing_ends_in_the_sponsor_notice() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    let pair_and_connect = |app: &mut App| -> Result<(), String> {
        app.update(key(KeyCode::Char('n')));
        app.update(Msg::Paste(test_p2p_code()));
        let generation = app
            .update(key(KeyCode::Enter))
            .iter()
            .find_map(|effect| match effect {
                Effect::ConnectP2pCode { generation, .. } => Some(*generation),
                _ => None,
            })
            .ok_or("no pairing sent")?;
        app.update(connect_event(
            generation,
            STATE_EVENT,
            json!({"host": "studio", "state": "connecting", "paired": {"name": "studio"}}),
        ));
        app.update(connect_event(
            generation,
            STATE_EVENT,
            json!({"host": "studio", "state": "connected"}),
        ));
        Ok(())
    };
    pair_and_connect(&mut app)?;
    assert_eq!(step(&app), Some(&Step::Connected));
    let buffer = render(&app)?;
    let text = screen(&buffer);
    assert!(text.contains("Connected to studio"), "{text}");
    assert!(text.contains("give it a star:"), "{text}");
    // On the smallest terminal the TUI draws, both choices the keys act on
    // still show.
    app.update(Msg::Resize(40, 8));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("▌ close") && text.contains("don't show this again"),
        "{text}"
    );
    app.update(Msg::Resize(100, 30));
    // The click below hits where the last frame drew the address.
    let buffer = render(&app)?;
    let opens = |effects: Vec<Effect>| -> Vec<String> {
        effects
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::OpenUrl(url) => Some(url),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        opens(app.update(key(KeyCode::Char('s')))),
        [sponsor::REPOSITORY_URL]
    );
    assert_eq!(
        opens(app.update(key(KeyCode::Char('d')))),
        [sponsor::SPONSOR_URL]
    );
    let (x, y) = (0..buffer.area.height)
        .find_map(|y| {
            let line = row(&buffer, y);
            let at = line.find(sponsor::shown_url())?;
            Some((u16::try_from(line[..at].chars().count()).ok()?, y))
        })
        .ok_or("no address")?;
    // The address from its first cell; the cell before it is no link.
    assert!(opens(app.update(click(x - 1, y))).is_empty());
    assert_eq!(opens(app.update(click(x, y))), [sponsor::SPONSOR_URL]);
    assert_eq!(step(&app), Some(&Step::Connected));
    assert!(!sponsor_notice_off(&app.update(key(KeyCode::Char('x')))));
    assert_eq!(step(&app), Some(&Step::Connected));
    // Esc closes without saving, also with "don't show this again" selected.
    app.update(key(KeyCode::Down));
    assert!(!sponsor_notice_off(&app.update(key(KeyCode::Esc))));
    assert!(app.dialog.is_none());
    // The next notice opens on "close", so enter alone keeps the notice on.
    pair_and_connect(&mut app)?;
    assert!(!sponsor_notice_off(&app.update(key(KeyCode::Enter))));
    assert!(app.dialog.is_none());
    pair_and_connect(&mut app)?;
    app.update(key(KeyCode::Down));
    assert!(sponsor_notice_off(&app.update(key(KeyCode::Enter))));
    assert!(app.dialog.is_none());

    // Turned off, a pairing closes as any connect does.
    pair_and_connect(&mut app)?;
    assert!(app.dialog.is_none(), "{:?}", app.dialog);

    // The user config as the options page saves it: on again, then off
    // because the relays are not the ones devlanes runs.
    let saved = |source: &str| {
        Msg::Settings(devlanes_tui::settings::Reply::Loaded {
            path: "config.yaml".into(),
            source: Ok(source.into()),
            error: None,
        })
    };
    app.update(saved("remote:\n  sponsor_notice: true\n"));
    pair_and_connect(&mut app)?;
    assert_eq!(step(&app), Some(&Step::Connected));
    app.update(key(KeyCode::Enter));
    app.update(saved(
        "remote:\n  relays: ['https://relay.example.invalid']\n",
    ));
    pair_and_connect(&mut app)?;
    assert!(app.dialog.is_none(), "{:?}", app.dialog);

    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    type_text(&mut app, "hetzner");
    let (generation, host) = opened(&app.update(key(KeyCode::Enter))).ok_or("not sent")?;
    app.update(connect_event(
        generation,
        STATE_EVENT,
        json!({"host": host, "state": "connected"}),
    ));
    assert!(app.dialog.is_none(), "{:?}", app.dialog);
    assert!(app.sponsor_notice);
    Ok(())
}

/// The pairing modal asks the daemon only when a key tells it to: `p` for a
/// pairing code, which starts this machine's peer-to-peer networking, and
/// `s` for a short pairing code, one request at a time. Neither drawing nor
/// ticks nor polls ask, and a late answer for a replaced modal is dropped.
#[tokio::test]
async fn the_pairing_modal_asks_for_the_short_code_only_when_told() -> TestResult {
    let mut app = boxes_app(100, 40, json!([])).await;
    let asks = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::Pair { .. } | Effect::MintShortCode { .. }))
            .count()
    };
    assert_eq!(asks(&app.update(key(KeyCode::Char('p')))), 1);
    // A held or repeated p while the answer is out asks nothing more.
    let held = Msg::Key(KeyEvent {
        kind: crossterm::event::KeyEventKind::Repeat,
        ..KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE)
    });
    assert_eq!(asks(&app.update(held)), 0);
    assert_eq!(asks(&app.update(key(KeyCode::Char('p')))), 0);
    let first = pair_generation(&app);
    app.update(paired(&app, Ok(pair_reply(&test_p2p_code()))));
    for _ in 0..3 {
        assert_eq!(asks(&app.update(Msg::Tick)), 0);
        render(&app)?;
        assert_eq!(asks(&app.update(Msg::Boxes(Ok(json!({"items": []}))))), 0);
    }
    assert!(!screen(&render(&app)?).contains("--code"));

    // Within a second of the answer, p asks nothing: a held p on Windows
    // comes as presses, not repeats.
    assert_eq!(asks(&app.update(key(KeyCode::Char('p')))), 0);
    after_a_while(&mut app);
    assert_eq!(asks(&app.update(key(KeyCode::Char('p')))), 1);
    // A late answer to the replaced modal's request is not shown.
    app.update(Msg::Paired {
        generation: first,
        result: Ok(pair_reply("dlp1stale")),
    });
    assert!(matches!(
        &app.dialog,
        Some(Dialog::Pair(dialog)) if dialog.state == PairState::Loading
    ));
    assert_eq!(asks(&app.update(key(KeyCode::Char('s')))), 0, "nothing yet");
    app.update(paired(&app, Ok(pair_reply(&test_p2p_code()))));
    // `s` waits a second after an answer too, as a held `s` on Windows
    // comes as presses.
    assert_eq!(asks(&app.update(key(KeyCode::Char('s')))), 0, "too soon");
    after_a_while(&mut app);
    assert_eq!(asks(&app.update(key(KeyCode::Char('s')))), 1);
    assert_eq!(
        asks(&app.update(key(KeyCode::Char('s')))),
        0,
        "one at a time"
    );
    app.update(short_minted(&app, Ok(short_reply("K7QM-3XWD"))));
    assert_eq!(
        asks(&app.update(key(KeyCode::Char('s')))),
        0,
        "too soon after the short code"
    );
    let text = screen(&render(&app)?);
    assert!(text.contains(&test_p2p_code()[..40]), "{text}");
    assert!(text.contains("--code K7QM-3XWD"), "{text}");
    Ok(())
}

/// `o` in the pair-off modal and in the view opens the options on
/// `remote.allow_connections`, and closing them asks for the clients again,
/// whose note then says whether connections are on.
#[tokio::test]
async fn o_opens_the_options_on_allow_connections() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    app.update(Msg::Clients(Ok(json!({"items": [], "now_ms": 0,
        "require_pairing": true, "allow_connections": false}))));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("Connections to this machine are off. Press o to turn them on."),
        "{text}"
    );
    assert!(row(&render(&app)?, 29).contains("o options"), "the footer");
    app.update(key(KeyCode::Char('p')));
    let off = RpcError::new("connections_off", json!({"invalid": false}), 4);
    app.update(paired(&app, Err(ApiError::Rpc(off))));
    assert!(screen(&render(&app)?).contains("o options"));
    app.update(key(KeyCode::Char('o')));
    match &app.dialog {
        Some(Dialog::Settings(settings)) => assert_eq!(
            settings.selected().map(|item| item.key.as_str()),
            Some("remote.allow_connections")
        ),
        other => return Err(format!("no options page: {other:?}").into()),
    }
    // Esc leaves the options for the menu.
    let effects = app.update(key(KeyCode::Esc));
    assert!(
        effects.iter().any(|e| matches!(e, Effect::FetchClients)),
        "{effects:?}"
    );
    app.update(key(KeyCode::Esc));
    assert!(app.dialog.is_none());

    // Invalid remote settings say so instead.
    app.update(Msg::Clients(Ok(json!({"items": [], "now_ms": 0,
        "require_pairing": true, "allow_connections": false, "remote_invalid": true}))));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("because config.yaml has invalid remote settings"),
        "{text}"
    );
    assert!(text.contains("doctor to see them."), "{text}");
    app.update(key(KeyCode::Char('o')));
    assert!(matches!(app.dialog, Some(Dialog::Settings(_))));
    Ok(())
}

/// While the command is saved Esc and a click outside do nothing, and a
/// save that fails shows why under the form, which stays as typed.
#[tokio::test]
async fn saving_a_command_holds_the_modal_and_reports_a_failure() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    type_text(&mut app, "acme");
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));
    app.update(key(KeyCode::Char(' ')));
    app.update(key(KeyCode::Tab));
    app.update(key(KeyCode::Tab));
    type_text(&mut app, "docker exec -i acme devlanes tunnel --stdio");
    let effects = app.update(key(KeyCode::Enter));
    let generation = effects
        .iter()
        .find_map(|e| match e {
            Effect::SaveBoxCommand { generation, .. } => Some(*generation),
            _ => None,
        })
        .ok_or("no save")?;
    assert!(matches!(step(&app), Some(Step::Saving)));
    let effects = app.update(key(KeyCode::Esc));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(matches!(step(&app), Some(Step::Saving)));
    assert_eq!(notice(&app), "");
    app.update(click(0, 0));
    assert!(matches!(step(&app), Some(Step::Saving)), "a click outside");
    app.update(Msg::BoxSaved {
        generation,
        result: Err("config.yaml is not valid YAML".into()),
    });
    assert!(matches!(step(&app), Some(Step::Form)));
    let text = screen(&render(&app)?);
    assert!(
        text.contains("config.yaml was not changed: config.yaml is not valid YAML"),
        "{text}"
    );
    match &app.dialog {
        Some(Dialog::Connect(dialog)) => {
            assert_eq!(
                dialog.form.command,
                "docker exec -i acme devlanes tunnel --stdio"
            );
        }
        other => return Err(format!("no form: {other:?}").into()),
    }
    Ok(())
}

/// The form reads the commands config.yaml has: a new command for a box
/// that has one asks first, a connected box keeps its command, and an SSH
/// name with a command says it runs that.
#[tokio::test]
async fn the_form_knows_the_configured_boxes() -> TestResult {
    let hosts = json!([{"host": "live", "state": "connected", "transport": "command"}]);
    let mut app = boxes_app(100, 30, hosts).await;
    let effects = new_ssh_box(&mut app);
    assert!(
        effects.iter().any(|e| matches!(e, Effect::LoadBoxCommands)),
        "{effects:?}"
    );
    let docker = |name: &str| {
        (
            name.to_owned(),
            ["docker", "exec", "-i", name].map(String::from).to_vec(),
        )
    };
    app.update(Msg::BoxCommands([docker("acme"), docker("live")].into()));
    type_text(&mut app, "acme");
    let text = screen(&render(&app)?);
    assert!(
        text.contains("acme has a command in config.yaml, so devlanes runs that"),
        "{text}"
    );
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));
    app.update(key(KeyCode::Char(' ')));
    app.update(key(KeyCode::Tab));
    app.update(key(KeyCode::Tab));
    type_text(&mut app, "wsl.exe -d Ubuntu");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.is_empty(), "{effects:?}");
    let text = screen(&render(&app)?);
    assert!(
        text.contains("config.yaml already runs docker exec -i acme for acme."),
        "{text}"
    );
    let effects = app.update(key(KeyCode::Enter));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::SaveBoxCommand { host, .. } if host == "acme")),
        "{effects:?}"
    );

    let hosts = json!([{"host": "live", "state": "connected", "transport": "command"}]);
    let mut app = boxes_app(100, 30, hosts).await;
    new_ssh_box(&mut app);
    app.update(Msg::BoxCommands([docker("live")].into()));
    type_text(&mut app, "live");
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));
    app.update(key(KeyCode::Char(' ')));
    app.update(key(KeyCode::Tab));
    app.update(key(KeyCode::Tab));
    type_text(&mut app, "wsl.exe -d Ubuntu");
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.is_empty(), "{effects:?}");
    let text = screen(&render(&app)?);
    assert!(
        text.contains("live is connected now. Press d on it to disconnect it first."),
        "{text}"
    );
    Ok(())
}

/// A click outside the modal while it asks something leaves the question
/// open; Esc still closes it.
#[tokio::test]
async fn a_click_outside_keeps_the_question() -> TestResult {
    let mut app = boxes_app(100, 30, json!([])).await;
    new_ssh_box(&mut app);
    type_text(&mut app, "hetzner");
    let (generation, _) = opened(&app.update(key(KeyCode::Enter))).ok_or("no connect")?;
    app.update(connect_event(
        generation,
        PROMPT_EVENT,
        json!({"host": "hetzner", "kind": "secret", "stream_id": 4, "prompt": "Password:"}),
    ));
    render(&app)?;
    let effects = app.update(click(0, 0));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(matches!(step(&app), Some(Step::Prompt(_))));
    let effects = app.update(key(KeyCode::Esc));
    assert!(app.dialog.is_none());
    assert!(
        effects.iter().any(|e| matches!(e, Effect::ConnectDetach)),
        "{effects:?}"
    );
    Ok(())
}

/// The whole loop with the real executor: a box reached by a command is
/// saved to config.yaml in the devlanes home before it connects.
#[tokio::test]
async fn drive_saves_a_command_box_to_the_user_config() -> TestResult {
    let home = tempfile::tempdir()?;
    let mut fake = FakeApi::with_lanes(mixed_lanes());
    fake.home = Some(home.path().to_path_buf());
    let api = Arc::new(fake);
    let mut keys = vec![shifted('B'), key(KeyCode::Char('n'))];
    keys.extend(ssh_keys());
    keys.extend("acme".chars().map(|c| key(KeyCode::Char(c))));
    keys.push(Msg::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));
    keys.push(key(KeyCode::Char(' ')));
    keys.push(key(KeyCode::Tab));
    keys.push(key(KeyCode::Tab));
    keys.extend(
        "docker exec -i acme devlanes tunnel --stdio"
            .chars()
            .map(|c| key(KeyCode::Char(c))),
    );
    keys.push(key(KeyCode::Enter));
    run_keys(
        Arc::clone(&api),
        presses(keys),
        &["connected to acme"],
        |calls| calls.iter().any(|c| c == "connect acme"),
    )
    .await?;
    let config = std::fs::read_to_string(home.path().join("config.yaml"))?;
    let parsed = devlanes_config::parse_user(&config)?;
    assert_eq!(
        parsed.remote.boxes["acme"].command,
        [
            "docker", "exec", "-i", "acme", "devlanes", "tunnel", "--stdio"
        ]
    );
    Ok(())
}

/// The whole loop with the real executor: `connect` is sent, and the short
/// pairing code and the passphrase typed in the modal reach the daemon on
/// their streams.
#[tokio::test]
async fn drive_answers_the_code_and_the_passphrase() -> TestResult {
    let fake = FakeApi::with_lanes(mixed_lanes());
    *fake.prompts.lock().map_err(|e| e.to_string())? = vec![
        (
            "code".into(),
            "short pairing code from `devlanes daemon pair --short` on the box:".into(),
        ),
        ("secret".into(), "Enter passphrase for key:".into()),
    ];
    let api = Arc::new(fake);
    let typed = |text: &str| -> Vec<Msg> { text.chars().map(|c| key(KeyCode::Char(c))).collect() };
    let mut steps = presses(vec![shifted('B'), key(KeyCode::Char('n'))]);
    steps.extend(presses(ssh_keys()));
    steps.extend(presses(typed("hetzner")));
    steps.extend(presses(vec![key(KeyCode::Enter)]));
    steps.push(Script::Screen("needs a short pairing code"));
    steps.extend(presses(typed("K7QM-3XWD")));
    steps.extend(presses(vec![key(KeyCode::Enter)]));
    steps.push(Script::Screen("Enter passphrase for key:"));
    steps.extend(presses(typed("hunter2")));
    steps.extend(presses(vec![key(KeyCode::Enter)]));
    run_keys(
        Arc::clone(&api),
        steps,
        &["connected to hetzner"],
        |calls| calls.iter().any(|c| c == "answer 4 hunter2"),
    )
    .await?;
    let calls = api.calls();
    let order: Vec<&String> = calls
        .iter()
        .filter(|c| c.starts_with("connect ") || c.starts_with("answer "))
        .collect();
    assert_eq!(
        order,
        ["connect hetzner", "answer 3 K7QM-3XWD", "answer 4 hunter2"],
        "{calls:?}"
    );
    Ok(())
}
