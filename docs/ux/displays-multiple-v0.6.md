# EggOS v0.6 Several screens in Settings > Display: design brief (#231)

Design by Claude Fable (D16) for the desktop GUI front-end (D22) of the three screen keys of
#231: `display.arrangement` (`extend`, the default, or `mirror`), `display.main` (`auto`, the
default: the built-in screen when there is one, else the first screen found; `built-in`;
`external`) and `display.others` (`right`, the default; `left`; `above`; `below`), saved to the
settings file and applied at once, like `display.rotation`. The CLI (`settings set
display.arrangement mirror`) and MCP (`settings_set`) exist through the generic keys; this brief
adds the pane's rows, the same writes. It extends `display-rotation-v0.5.md`,
`display-resolution-v0.4.md` and `displays-mouse-v0.3.md` section 2: the same grid, tokens,
type and voice; three dropdowns (`toolkit-v0.4.md` section 3, no toolkit addition) and two
lines. Numbers are px at 1x in pane coordinates (origin window x 176, y 0; 464 wide, right edge
x 448) and double at 2x; a change is one whole-desktop damage, no motion.

**The data.** `Facts` gains `screens` (each a name `Built-in`, `DisplayPort 1`, `HDMI 1`,
`USB-C 1`, its `width × height`, and whether it is the main one; connector order, at most 8
shown), `arrangement`, `main` and `others` (the saved values' indexes in `DISPLAY_ARRANGEMENTS`,
`DISPLAY_MAINS` and `DISPLAY_OTHERS`). The dropdowns show the saved settings; the lines say what
is on the screens.

## 1. Layout

The block sits **under the rotation line and before `Pointer`**: the picture settings stay
together, and `Pointer` and `Layout` move down. With **one screen** the three rows are hidden
and one line replaces them (section 3), so the pane does not show choices that change nothing.

| # | Widget | Place and size | Text and colour | Shown |
|---|--------|----------------|-----------------|-------|
| 18 | label | (16, 316) | `Arrangement` in `text` | several screens |
| 19 | dropdown, name `Arrangement` | (288, 310), 160x28, ends at x 448 | `Extend`, `Mirror` | several screens |
| 20 | label | (16, 356) | `Main screen` in `text` | several screens |
| 21 | dropdown, name `Main screen` | (288, 350), 160x28 | `Automatic`; `Built-in` when a built-in screen exists; `External` when an external one does | several screens |
| 22 | label | (16, 396) | `Other screens` in `text`; `text.dim` while 23 is disabled | several screens |
| 23 | dropdown, name `Other screens` | (288, 390), 160x28 | `Right of main`, `Left of main`, `Above main`, `Below main`; **disabled** while `Mirror` is saved (nothing to place) | several screens |
| 24 | label, 432 wide | (16, 436); (16, 316) with one screen | the screens line 1 (section 3), `text.dim` or `text` | always |
| 25 | label, 432 wide | (16, 456) | the screens line 2 (section 3) in `text.dim` | several screens |
| 13 | label | (16, 496); (16, 356) with one screen | `Pointer` (was 316: **+180**, or +40) | |
| 14 | label, right-aligned | ends at x 448, cell top 496 (356) | `Software` | |
| 15 | label | (16, 536); (16, 396) | `Layout` (was 356) | |
| 16 | dropdown, name `Layout` | (288, 530); (288, 390) | as today | |
| 17 | label | (16, 576); (16, 436) | the layout line (was 396) | |

- Widgets 1 to 12 stay where they are; 18 to 25 are new; `SCREENS_TOP` is 316 and
  `LAYOUT_TOP` becomes 536 (396 with one screen), set with `set_place` as the Components pane
  moves its rows. Content ends at y 592 (452), so **`DISPLAY_PANE_HEIGHT` becomes 608 with
  several screens and 468 with one**; past the window's 440 the pane scrolls in the window's
  scroll view, as Components does. Display holds 25 widgets; `CAPACITY`'s base rises by 8 (207
  to 215), the installer's `dialog::CAPACITY` with it.
- **Option words**: `Extend` and `Mirror` are the keys' own words, capitalised; `Automatic`,
  `Built-in`, `External` likewise (`External` is the first external screen, which the line
  names). The `Other screens` options say what they are relative to, `Right of main`, so the
  row reads as a sentence; the widest, `Below main`, is 10 characters, nothing is ellipsised.
  A `Main screen` option whose screen is not connected is **left out** (the toolkit's dropdown
  has no disabled rows, the resolution brief's rule); a saved `built-in` on a machine without one
  is shown as `Automatic`, which is what is in force, and the line says so.
- The block is drawn from `Facts::screens`, which the window re-reads on every `ScreensChanged`
  (section 4), so a plug or unplug shows or hides the rows in place.

## 2. The choice

- **Choosing** (`Response::Chosen` on 19, 21 or 23) asks the program for
  `Request::SetDisplayArrangement(index)`, `SetDisplayMain(index)` or `SetDisplayOthers(index)`,
  each of which **saves, then applies** (`save_display_<key>`, then the server's `SET_SCREENS`
  with the three values), the two steps `settings set display.<key> <value>` takes. The desktop
  re-lays itself in that frame: the panel or taskbar moves to the new main screen, windows on a
  screen that is no longer part of the desktop (a mirror's second screen) move onto the main
  one, the Settings window keeps its place when its screen stays. The program reports back with
  `display_screens_saved(key, saved, applied)`, which the pane shows through `screens_saved`.
- **No countdown** (the rotation brief's reasoning): every screen keeps a picture under every
  value, the pointer reaches every screen, and the way back is one choice (`Home` on a focused
  dropdown chooses the default).
- **`Mirror`** disables `Other screens` (its saved value is kept and comes back with `Extend`).
  Every mirror shows the whole main picture, as large as it fits with its shape kept, in the
  middle, with black beside it or above and below when its shape is another (#236); line 2 says
  which (section 3).
- **A failed save** chooses nothing: the dropdown goes back to the saved option, nothing is
  applied, and line 1 says why in `text`. A save that worked but an apply the server refused
  keeps the chosen option and says so. **No disk**: the dropdowns stay enabled and line 1 says
  the choice lasts until power-off, as `Rotation`'s does.
- A value set from the CLI or MCP shows the next time the window is focused, as `Rotation`'s.

## 3. The screens lines (widgets 24 and 25)

`N` is a screen's name and size, `Built-in 1280 × 800` (`×` U+00D7). First match wins for line
1; line 2 shows only with several screens.

| State | Line 1 (24) | Colour |
|-------|-------------|--------|
| save refused (`EPERM`, `EACCES`) | `Not allowed: this user may not arrange the screens.` | `text` |
| save failed otherwise | `No disk attached: the screen settings could not be saved.` | `text` |
| saved, apply refused | `Saved for the next boot, but the window server did not take it.` | `text` |
| no disk | `No disk attached: the screen settings last until power-off.` | `text.dim` |
| one screen | `One screen: Built-in 1280 × 800. Plug in a monitor to use two.` | `text.dim` |
| several | `Main: Built-in 1280 × 800, with the panel and new windows.` (`Main: HDMI 1 1920 × 1080, ...` when it is the main) | `text.dim` |

| State | Line 2 (25) |
|-------|-------------|
| two, extend | `Right of it: HDMI 1 1920 × 1080.` (`Left of it`, `Above it`, `Below it`) |
| three or more, extend | `Right of it, in a row: HDMI 1 1920 × 1080, DisplayPort 1 2560 × 1440.` |
| mirror, same size | `HDMI 1 1920 × 1080 shows the same picture.` (several: `HDMI 1 1920 × 1080 and DisplayPort 1 2560 × 1440 show the same picture.`) |
| mirror, another size, same shape | `HDMI 1 1920 × 1080 shows the same picture, scaled to its size.` |
| mirror, another shape | `HDMI 1 1920 × 1080 shows the same picture, with black beside it.` |
| placed by hand (section 9) | `Placed as drawn: HDMI 1 1920 × 1080.` |
| saved `built-in` with no built-in screen (or `external` with none) | `Automatic is in force: there is no built-in screen.` (`... no external screen.`) |

The state lines are `text.dim` even right after a choice (the screens already show the result),
the error lines `text`. Line 2 is ellipsised by `shortened` at 432 px when five monitors do not
fit; `wm show` lists every screen (section 5). Showing the pane again puts the state lines
back. The widest common line 2, the larger-mirror one, is about 380 px.

## 4. Plugging and unplugging while Settings is open

- The server tells every client `ScreensChanged` within a second of a plug or unplug (#231);
  the window re-reads `GET_SCREENS` and the three keys and re-lays the pane **in that frame**:
  one screen to two shows the rows and line 2 and moves `Pointer` and `Layout` down 140; two
  to one hides them and moves them up; the `Main screen` options are rebuilt (`External`
  appears or goes). The focus stays on the control it was on; when that control hides, it goes
  to the `Rotation` dropdown. A dropdown whose popup is open closes it (its rows may have
  changed). Nothing else in the window moves.
- **The shell shows a notice** (the existing `notice(text)` of `desktop-v0.3-gui.md` 6.4 item
  2: 320x40, 3000 ms, closed by any key or button-down), on the main screen: `HDMI 1 connected,
  right of Built-in` (`left of`, `above`, `below`; `mirroring Built-in` under `Mirror`; `HDMI 1
  connected as the main screen` when `display.main` makes it so) and `HDMI 1 disconnected`.
  No notice at boot for the screens found then, and none on a phone (the shade's status says
  it, section 6). The notice is the shell's whether Settings is open or not.
- Windows on a screen that was unplugged move onto the main screen, clamped into its work area
  (the server's resize rule); the panel or taskbar moves when the main screen was the one
  unplugged (`auto` falls back to the first screen left).

## 5. Focus, keys, pointer and what an agent sees

- **Tab** from the sidebar list: `Resolution`, the `Scale` group, `Rotation`, `Arrangement`,
  `Main screen`, `Other screens` (skipped while disabled or hidden), `Layout`, then wraps;
  Shift+Tab the reverse. Showing the pane does not move the focus.
- **On a dropdown** the toolkit's keys stand: Space, Enter or Alt+Down open it; Up/Down on the
  closed dropdown choose the previous or next option at once, each step one save and one apply;
  Home the first option (`Extend`, `Automatic`, `Right of main`), End the last; a letter jumps
  (`m` to `Mirror`, `e` to `External`, `b` to `Below main`); Esc closes the popup with no write.
  Popups open below their buttons: (276, 342, 184, 66), (276, 382, 184, 34 + 32 x options) and
  (276, 422, 184, 130) in pane coordinates.
- **Pointer**: `Arrow`; press, slide and release on a row chooses it.
- **Accessibility**: each label is its dropdown's name, so a screen reader and `wm show` say
  `Arrangement, Extend`, `Main screen, Automatic`, `Other screens, Right of main`; the two lines
  are `label`s with their drawn text. High contrast and reduced motion change nothing here.
- **`wm show` (D161)**: three `combo-box`es named `Arrangement`, `Main screen` and `Other
  screens` (the last flagged `disabled` under `Mirror`; all three absent with one screen),
  values the saved options' texts, their `list-item`s with the saved one `selected`; the
  `label`s `Arrangement`, `Main screen`, `Other screens`; the screens lines as `label`s; and,
  new, a `list` named `Screens` valued `2 screens` with one `list-item` per screen, name
  `HDMI 1`, value `1920 × 1080, right of main` (`main`; `mirroring`), so an agent reads every
  screen even when line 2 is ellipsised (a read-only list, no actions, drawn nowhere: the
  lines are its picture). `select` on an option is the same write as the click; `settings_get`
  and `settings_set` are the agent's way (D22); nothing here is person-only or destructive.
- **Search words** added to Display: `monitor`, `second screen`, `external display`, `mirror`,
  `extend`, `projector`, `HDMI`, `DisplayPort`, `USB-C`, `arrange`, `main screen`, `primary`.
  Each matches Display and nothing else.

## 6. Every device class (D23)

- **Phone** (one column; a phone on a USB-C monitor is the case): with one screen the line at
  (16, 416) after the rotation line, `Pointer` at cell top 456. With several, after the
  rotation line at (16, 380): `Arrangement` at (16, 416) with its dropdown at (16, 440), the
  width minus 32, 48 tall; `Main screen` at (16, 500), dropdown (16, 524); `Other screens` at
  (16, 584), dropdown (16, 608); the lines at (16, 668) and (16, 688), each wrapping to a
  second line when wider than the column (`settings-forms-v0.5.md` R9); `Pointer` at cell top
  736; `Layout` at (16, 776) with its dropdown at (16, 800). The shade's status line says
  `HDMI 1 connected` for 3 s in place of a notice. Popup rows 48 tall.
- **Tablet / touch**: the desktop layout on the 48 px pitch with 40 px controls: `Arrangement`
  at cell top 364 with its dropdown at (288, 352), 160x40; `Main screen` 412 / (288, 400);
  `Other screens` 460 / (288, 448); the lines at 508 and 528; `Pointer` 572; `Layout` 620 with
  its dropdown at (288, 608); the layout line 668. One screen: the line at 364, `Pointer` 412.
- **TV (scale 2)**: everything doubles; Down from `Rotation` puts the ring on `Arrangement`,
  then `Main screen`, `Other screens`, `Layout`; OK opens a popup, Up/Down move, OK chooses,
  Back closes. A TV is usually one screen: the line and no rows.
- **Wearable**: left out. **Headless**: no pane; `settings set` and `settings_set` are the
  whole capability, and `GET_SCREENS` through `wm screens` (listed) for scripts.

## 7. Acceptance (host tests, default 640x440, scale 1x, window coordinates; `Facts::example()`
with `screens` [`Built-in` 1280 × 800 main, `HDMI 1` 1920 × 1080], `arrangement` 0, `main` 0,
`others` 0, `on_disk` true unless said)

1. `CAPACITY`'s base is 215 and the tree holds it; the Display pane is 608 tall with two
   screens and 468 with one, the others 348.
2. `Arrangement` at (192, 316) with its dropdown at (464, 310, 160, 28) showing `Extend` with
   2 options; `Main screen` at (192, 356), dropdown (464, 350) showing `Automatic` with 3
   options `Automatic`, `Built-in`, `External`; `Other screens` at (192, 396), dropdown
   (464, 390) showing `Right of main` with 4 options, enabled; line 1 at (192, 436) `Main:
   Built-in 1280 × 800, with the panel and new windows.` in `text.dim`; line 2 at (192, 456)
   `Right of it: HDMI 1 1920 × 1080.`; `Pointer` at (192, 496), `Software` ending at 624;
   `Layout` at (192, 536) with its dropdown at (464, 530); the layout line at (192, 576).
   Widgets 1 to 12 are unmoved.
3. One screen (`Built-in` alone): widgets 18 to 23 and 25 hidden; line 1 at (192, 316) `One
   screen: Built-in 1280 × 800. Plug in a monitor to use two.`; `Pointer` at (192, 356),
   `Layout` at (192, 396), the layout line at (192, 436); the pane 468 tall.
4. A press at (540, 324) opens the popup (452, 342, 184, 66), `>` on `Extend`; a click at
   (540, 391), the second row, asks for `SetDisplayArrangement(1)` once; after
   `display_screens_saved(Arrangement, Ok(()), Ok(()))` the dropdown shows `Mirror`, `Other
   screens` is disabled with its label `text.dim`, line 2 reads `HDMI 1 1920 × 1080 shows the
   same picture, with black beside it.`; `HDMI 1` 2560 × 1600 instead reads `... scaled to
   its size.`; choosing `Extend` again enables `Other screens` showing `Right of main` still.
5. Down on the focused closed `Other screens` from `Right of main` asks for
   `SetDisplayOthers(1)` and line 2 reads `Left of it: HDMI 1 1920 × 1080.`; End asks for 3
   (`Below it`). Choosing `External` on `Main screen` asks for `SetDisplayMain(2)` and line 1
   reads `Main: HDMI 1 1920 × 1080, with the panel and new windows.`, line 2 `Right of it:
   Built-in 1280 × 800.`.
6. Three screens (`DisplayPort 1` 2560 × 1440 added): line 2 `Right of it, in a row: HDMI 1
   1920 × 1080, DisplayPort 1 2560 × 1440.`; under `Mirror` `HDMI 1 1920 × 1080 and DisplayPort
   1 2560 × 1440 show the same picture.`; the `Screens` list has 3 items. Two external screens
   and no built-in: `Main screen` offers `Automatic` and `External` only; with `built-in`
   saved the dropdown shows `Automatic`, line 1 keeps its `Main: ...` form and line 2 reads
   `Automatic is in force: there is no built-in screen.`
7. Tab from `Rotation` focuses `Arrangement`, then `Main screen`, then `Other screens`, then
   `Layout`; under `Mirror` Tab skips `Other screens`; with one screen Tab goes from
   `Rotation` to `Layout`.
8. `screens_changed` with a second screen while the one-screen pane shows and `Rotation`
   focused: the rows appear at their places, `Pointer` moves to 496, the focus stays on
   `Rotation`, the pane is 608 tall; the reverse while `Main screen` is focused hides the rows
   and puts the focus on `Rotation`; an open `Arrangement` popup closes. The shell's notice
   after the plug reads `HDMI 1 connected, right of Built-in` at the main screen's work-area
   top + 16, and `HDMI 1 disconnected` after the unplug; under `Mirror`, `HDMI 1 connected,
   mirroring Built-in`.
9. `display_screens_saved(Main, Err(EPERM), ..)` puts `Automatic` back and line 1 reads `Not
   allowed: this user may not arrange the screens.` in `text`; `Err(ENOENT)` reads `No disk
   attached: the screen settings could not be saved.`; `(Ok(()), Err(ENODEV))` keeps `External`
   and reads `Saved for the next boot, but the window server did not take it.`. `on_disk`
   false: the dropdowns enabled and line 1 `No disk attached: the screen settings last until
   power-off.` in `text.dim`.
10. Narrower than 448 with two screens: `Arrangement` at pane (16, 416), its dropdown at
    (16, 440), the width minus 32, 48 tall; `Pointer` at cell top 736; with one screen the
    line at (16, 416) and `Pointer` at 456.
11. `wm show` lists the three `combo-box`es with their values and options, the `Screens` list
    `2 screens` with `Built-in` `1280 × 800, main` and `HDMI 1` `1920 × 1080, right of main`;
    `monitor`, `mirror`, `second screen`, `HDMI` and `primary` each match Display and nothing
    else.
12. `settings get display.arrangement` after the click of test 4 prints `mirror`; after
    choosing `Extend` it prints `extend`.

## 8. Deviations and backend asks

Deviations: `Pointer`, `Layout` and the layout line move again (180 px with several screens,
40 with one); the Display pane has two heights and scrolls in the window's scroll view when
taller than 440; the `Screens` element is a drawn-nowhere list for agents.

For the backend (#231):

1. **`ScreensChanged`** to every client, and `GET_SCREENS` answering the name (`Built-in`,
   `HDMI 1`, ...), the size, the rect, the scale and `main` per screen, so the pane and
   `wm show` need no second source.
2. **`SET_SCREENS`** taking the three values at once and answering `ENODEV` when it cannot
   apply them, so the "did not take it" line is honest.
3. **The shell's notice** on plug and unplug with the sentences of section 4, from the same
   `ScreensChanged`; windows and the panel moved as section 4 says.
4. A read-only **`display.screens`** key (`Built-in 1280x800 main, HDMI 1 1920x1080`) for
   `settings get` and scripts, so the CLI tells what the pane's lines tell.

## 9. The picture: dragging screens into place, and each screen's own scale and rotation (#236)

With several screens the pane has five more widgets under line 2, in the grid and tokens above,
and everything after them moves down by 220 (`Pointer` at 716, the pane 828 tall):

| # | Widget | Place and size | Text and colour |
|---|--------|----------------|-----------------|
| 26 | screens picture, name `Screen positions` | (16, 484), 432x132 | the ground `progress_track` with 4 px corners; a box a screen, drawn to scale with 1 px between neighbours, its name in the middle; `button` with `text`, the chosen one `button_primary` with `icon_dark`; the main screen's box has a 3 px bar along its top, as its panel has |
| 27 | label | (16, 636) | `Scale of HDMI 1` in `text` |
| 28 | dropdown | (288, 630), 160x28 | `As the main screen`, `1x`, `2x` |
| 29 | label | (16, 676) | `Rotation of HDMI 1` in `text` |
| 30 | dropdown | (288, 670), 160x28 | `Upright`, `90° clockwise`, `Upside down`, `90° counter-clockwise` |

- **Dragging** a box moves it inside the picture; the others stay. Dropped, it goes to the
  nearest place where it touches another screen and covers none, and lines up with an edge or
  the middle of that screen when within a twentieth of the main screen's width. One drop is one
  save and one apply of `display.placement`. Esc before the release puts it back.
- **Keys**: the arrows choose the next or previous box; Shift and an arrow send the chosen
  screen to that side of the main one.
- **`Other screens`** shows `As placed below` while a screen has a place of its own; choosing a
  side forgets the places and puts the screens in a row again.
- **The chosen screen** starts as the first beside the main one. The main screen's scale and
  rotation are the rows at the top of the pane, so 28 and 30 are disabled while its box is
  chosen. Under `Mirror` the picture and 28 are disabled: the mirror picks its own size.
- **Agents**: a `list` named `Screen positions` with a `list-item` a screen, valued with its
  corner `x,y`; `select` chooses it and `set text` with `x,y` moves it.
- **`display.placement`** is the whole capability for `settings set` and MCP: `auto`, or
  `<screen>=<x>,<y>,<scale>,<degrees>` for each screen with `;` between them.
- **Phone**: the picture at (16, 716), the width minus 32; the scale's label at 868 and dropdown
  at 892, the rotation's at 952 and 976, `Pointer` at cell top 1044.
