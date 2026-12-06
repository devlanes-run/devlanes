---
name: devlanes-tui
description: Design rules for the devlanes TUI in crates/tui: how dialogs, panes, the top bar and notices are sized, placed, titled, worded and styled. Load before adding or changing anything the TUI draws, and before reviewing such a change.
metadata:
  internal: true
---

# Drawing the devlanes TUI

The TUI has one look. A new dialog follows these rules; a change that breaks one changes the rule here in the same pull request.

## Size and place

- R16. Everything is sized and placed from the terminal's size through the shared code, and follows a resize. Nothing has a position or width of its own, and nothing depends on a particular terminal. Dialogs go through `ui::dialog::render`, rows through `ui::fit` and `ui::spread`, text through `text::wrap` and `text::clip`. A dialog or view you add or change joins the size sweep in `crates/tui/tests/it/screens.rs` (`remote_dialogs_and_views_fit_every_size` or a sweep like it).
- R1. A dialog is centered on the whole terminal, never on a pane. Its width is its widest line plus 4. `dialog::render` does both, and `off_borders` may move it up to two rows off a border under it.
- R2. Body text wraps at 64 columns at most (`narrow` in `dialog::render`).
- R11. A dialog that may not fit keeps its key row and cuts its body with `…` (`compact`).

## Frame and title

- R3. The border has the focus color. A titled dialog carries a short lowercase noun phrase in its top border: `quit`, `keys`, `error`, `connect a box`, `pairing code`. The one exception is the sponsor notice after a pairing peer to peer (`paired`, `connected`, chosen in `ui::connect::shows_sponsor`): its border is pink (`theme.pink()`), bold where the focus border is. In that notice the word `Sponsor` and the key label `donate` are pink, and the word `star` and the key label `star` are yellow (`theme.star()`). No other dialog has a pink border or a colored key label.
- R13. Every confirm has a title: the action as a noun, such as `revoke`, `disconnect`, `forget`, `clean`. `Dialog::Confirm` takes it as `title`.

## Body

- R4. A confirm (`Dialog::Confirm`) asks its question on the first line, in bold (`prompt`). Then a blank line, the detail in plain text (`detail`, one sentence per entry), a blank line and the keys. A remote confirm has two detail sentences at most.
- R7. Dim text (`theme.quiet()`) is only for a one-line side note. Instructions are plain. The line the dialog is about is bold.
- R8. The value a dialog exists for stands alone, centered, and only the value is bold, with its expiry centered under it. A long value is cut into lines whose lengths differ by one character at most (`even_lines` in `ui/connect.rs`) and carries no added spaces, so a copy of a line is part of the value.
- R14. A dialog says what the user needs at that moment. What explains the feature goes to `docs/reference/tui.md`. What only matters after a failure appears after that failure.
- Words: one fact per sentence, no clause stacked on clause, no em dashes, nothing the key row already says. Load `writing-whip` before writing a string a user reads.
- Names: the `dlp1...` string is a pairing code and the short one a short pairing code, never a ticket. Connecting has no qualifier. The alternatives are over SSH and through a command. Say peer to peer, or `p2p` in a value column, only where the three must be told apart. Synced folders are deleted.

## Keys and rows

- R5. A destructive confirm uses `y ACTION` and `n cancel` (`strict: true`). A light one uses `enter ACTION` and `esc cancel`.
- R6. The key row is the last line: keys bold, labels dim, three spaces apart (`dialog::keys`). The sponsor notice's `star` and `donate` labels are the one exception (R3).
- R9. A selected row has the `▌` marker (`Glyph::Marker`) and the selection background (`theme.selection()`). A row that starts with a glyph or a checkbox puts it right after the marker (`▌● laptop`, `▌[x] web`). A row that starts with text puts a space after the marker (`▌ close`), as `dialog::choice_row` draws it. Some rows follow neither: the project tree (`ui/list.rs`) and the Monitor's table (`ui/monitor.rs`) put the marker in place of the row's first indent, the menu (`menu.rs`) indents its keys two spaces past it, and the options page's list of values (`settings.rs`) marks the chosen value with the marker right before its text.
- R10. Inside a selected row, a value becomes a reversed chip with `◂ ▸` only while it is being edited (`settings::editing_style`). A form row that holds one of a few values, such as Reach in the connect form, is edited whenever it has focus and changes with left and right.

## Top bar and states

- R12. A header notice (`App::set_notice`) is one short clause. The header gives it 24 columns at least and half the bar at most, so a notice longer than that is cut. The longer explanation goes to the dialog, the pane or the errors list.
- R15. A state that limits what the user can do, such as a read-only box lane, is said once, where the thing is named, in the attention color (`Tone::Attention`), as the right title of `render_box` does for a box lane. Not dim, and not in the footer.

## Screens

`crates/tui/screens/` holds every state at 80x24, 120x40 and 200x60. Add a scene in `crates/tui/examples/screens/scenes.rs` for a new state, regenerate as `crates/tui/screens/AGENTS.md` says, and look at each changed screen at 80x24 before committing.
