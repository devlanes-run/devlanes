---
name: devlanes-tui
description: Design rules for the devlanes TUI in crates/tui: how dialogs, panes, the top bar and notices are sized, placed, titled, worded and styled. Load before adding or changing anything the TUI draws, and before reviewing such a change.
metadata:
  internal: true
---

# Drawing the devlanes TUI

The TUI has one look. These rules come from the dialogs and views it already has. A new dialog follows them; a change that breaks one changes the rule here in the same pull request.

## Size and place

- R16. Everything is sized and placed from the terminal's size through the shared code, and follows a resize. Nothing has a position or width of its own, and nothing depends on a particular terminal. Dialogs go through `ui::dialog::render`, rows through `ui::fit` and `ui::spread`, text through `text::wrap` and `text::clip`. A dialog or view you add or change joins the size sweep in `crates/tui/tests/it/screens.rs` (`remote_dialogs_and_views_fit_every_size` or a sweep like it).
- R1. A dialog is centered on the whole terminal, never on a pane. Its width is its widest line plus 4. `dialog::render` does both, and `off_borders` may move it up to two rows off a border under it.
- R2. Body text wraps at 64 columns at most (`narrow` in `dialog::render`).
- R11. A dialog that may not fit keeps its key row and cuts its body with `…` (`compact`).

## Frame and title

- R3. The border has the focus color. A titled dialog carries a short lowercase noun phrase in its top border: `quit`, `keys`, `error`, `connect a box`, `pairing code`.
- R13. Every confirm has a title: the action as a noun, such as `revoke`, `disconnect`, `forget`, `clean`. `Dialog::Confirm` takes it as `title`.

## Body

- R4. A confirm asks its question on the first line, in bold. Then a blank line, the detail in plain text, a blank line and the keys. Two detail sentences at most.
- R7. Dim text is only for a one-line side note. Instructions are plain. The line the dialog is about is bold.
- R8. The value a dialog exists for stands alone, centered and bold, with its expiry centered under it. A long value is cut into lines of one length (`even_lines` in `ui/connect.rs`) and carries no added spaces, so a copy of a line is part of the value.
- R14. A dialog says what the user needs at that moment. What explains the feature goes to `docs/reference/tui.md`. What only matters after a failure appears after that failure.
- Words: one fact per sentence, no clause stacked on clause, no em dashes, nothing the key row already says. Load `writing-whip` before writing a string a user reads.

## Keys and rows

- R5. A destructive confirm uses `y ACTION` and `n cancel` (`strict`). A light one uses `enter ACTION` and `esc cancel`.
- R6. The key row is the last line: keys bold, labels dim, three spaces apart (`dialog::keys`).
- R9. A selected row has the `▌` marker and the selection background.
- R10. Inside a selected row, a value becomes a reversed chip with `◂ ▸` only while it is being edited (`settings::editing_style`). A form row that holds one of a few values, such as Reach in the connect form, is drawn the same way and changes with left and right.

## Top bar and states

- R12. A header notice is one short clause. The header gives it 24 columns at least and half the bar at most, so a notice longer than that is cut. The longer explanation goes to the dialog, the pane or the errors list.
- R15. A state that limits what the user can do, such as a read-only box lane, is said once, where the thing is named, in the attention color. Not dim, and not in the footer.

## Screens

`crates/tui/screens/` holds every state at 80x24, 120x40 and 200x60. Add a scene in `crates/tui/examples/screens/scenes.rs` for a new state, regenerate as `crates/tui/screens/AGENTS.md` says, and look at each changed screen at 80x24 before committing.
