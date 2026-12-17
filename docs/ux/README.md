# UX track: designing the desktop for switchers

EggOS should feel familiar on day one to someone coming from macOS, Windows or a Linux desktop
(GNOME, KDE Plasma), and then feel like an upgrade. This folder collects what those users expect
and how EggOS maps each habit, so the desktop (M12) is designed before it is built. A new look is designed by Claude Fable, once (D16;
CLAUDE.md note 1); more screens in a look already here, fixes and polish follow these files on the session's own model.
Sources: each platform's public user documentation and human interface guidelines, and observed
behaviour. A UX regression is treated like a performance regression.

## Designs
- `desktop-v0.3.md`: the v0.3.0 desktop (boot screen, tokens, wallpaper, top bar, terminal
  window, minimise, accessibility, rendering plan, implementation order for items 11-14).
- `terminal-v0.3.md`: the v0.3.0 terminal emulator (text area, ANSI subset, keyboard map,
  pointer).
- `desktop-v0.3-gui.md`: the v0.3.0 multi-window desktop (D126): the window server's
  `/dev/window` contract, window roles, stacking, chrome, move, resize, the switcher and
  keyboard operation (items 30-31), the shell (item 35: panels per profile, the launcher, desktop
  icons, the icon set, and section 6.4, Fable's details settled while it was built), and
  later the installer and Files.
- `windows-gui-v0.3.md`: Windows GUI programs on the v0.3.0 desktop (item 32): the Win32 message
  box as an EggOS dialog, the Win32 system colours inside a program's client area, and the
  `IDC_*` pointer mapping.
- `font-8x16.txt`: Egg Mono 8x16, the system font, every printable ASCII glyph as pixel art.
- `font-8x16-latin-1.txt`: Egg Mono's Latin-1 supplement (U+00A0-U+00FF) and `€`, 97 glyphs (D185).
- `keyboard-v0.3.md`: Settings' Keyboard pane, dead keys and the AltGr/Option layer as users feel
  them, and the notes on the Latin-1 glyphs (D185).
- `font-ui-16.txt`: Egg Sans 16, the proportional UI font of the toolkit, ASCII and Latin-1 as
  pixel art with each glyph's advance width (D132).
- `app-icons-v0.3.md`: installed apps' own icons (item 45, D148): where they show, no badge,
  the `app.icon` file and its blend, choosing and scaling the source image, `.zip` installs.
- `text-editor-v0.3.md`: the Text Editor (item 46, D149): the toolbar, the find bar and the
  path bar, the text view and gutter, the status bar, panels, notices, keys, the context menu,
  its place in the launcher and its icon.
- `network-v0.3.md`: the Settings `Network` pane and the bar's network indicator (D157):
  the five states named once for the GUI, `ip` and `net_status`, the pane's rows, the
  indicator's glyph, tooltip and click (designed; not built yet).
- `windows-tooltips-tray-v0.5.md`: Windows programs' tooltips (`tooltips_class32`, balloons,
  titled tips) and their notification-area icons in the bar (D355): look, placement, timing,
  clicks and the messages programs get, balloons as notices, and what the server needs.
- `date-time-v0.3.md`: the Settings `Date & time` pane and the bar's clock once the real-time
  clock sets it (item 29, D150).
- `command-model.md`: the Egg command model shared with EggDB (D160): the words, the JSON
  answers, the errors and their categories, effects and safety, and EggOS's tables; the
  canonical copy of the spec (CLI and MCP, not visual).
- `toolkit-v0.3.md`: the v0.3.0 GUI toolkit's widgets (text, buttons, checkboxes, radios,
  cards, lists, text fields, scroll views, focus and keyboard navigation) and the Settings
  app's first version (item 34).

## Principles
1. **Habits just work.** A user's muscle memory from their previous OS keeps working: shortcuts,
   window controls, where files live, how settings are found.
2. **Choose a "home" convention at first run, not a compromise.** First-run setup asks
   "Where are you coming from?" (macOS / Windows / GNOME / KDE) and sets shortcut layout, window
   control side, and dock/taskbar style accordingly. Every choice stays changeable in Settings.
3. **One action, many names.** Search in Settings and the launcher accepts every platform's term
   ("Control Panel", "System Settings", "Preferences"; "Trash", "Recycle Bin"; "Finder",
   "Explorer", "Files", "Dolphin").
4. **Accessibility is not a later feature.** Screen reader, keyboard-only use, scaling and contrast
   are part of the first desktop milestone.

## Keyboard shortcuts
The primary modifier follows the chosen profile: **Cmd** (macOS profile, `Super`/Win key on PC
keyboards acts as Cmd) or **Ctrl** (Windows, GNOME, KDE profiles).

| Action | macOS | Windows | GNOME | KDE | EggOS plan |
|--------|-------|---------|-------|-----|------------|
| Copy / paste / cut / undo | Cmd+C/V/X/Z | Ctrl+C/V/X/Z | Ctrl+… | Ctrl+… | primary modifier + C/V/X/Z, everywhere including terminals (terminal copy without breaking Ctrl+C = SIGINT: copy when there is a selection) |
| App launcher / search | Cmd+Space | Win | Super | Alt+F1 / Super | Super, and Cmd+Space in macOS profile; both always work |
| Switch apps | Cmd+Tab | Alt+Tab | Alt+Tab / Super+Tab | Alt+Tab | profile's key; the other also works |
| Switch windows of one app | Cmd+` | — | Alt+` | — | Alt+` / Cmd+` |
| Close window / quit app | Cmd+W / Cmd+Q | Alt+F4 / Ctrl+W | Ctrl+W / Ctrl+Q | Ctrl+W / Ctrl+Q | all honoured; quit asks only if unsaved work |
| Show desktop | F11 / Cmd+F3 | Win+D | unbound by default | Meta+D (Plasma 6) | Super+D in every profile, plus F11 in macOS profile |
| Lock screen | Ctrl+Cmd+Q | Win+L | Super+L | Super+L | Super+L in every profile, plus Ctrl+Cmd+Q in macOS profile |
| Screenshot | Cmd+Shift+3/4/5 | Win+Shift+S, PrtScn | PrtScn | PrtScn / Meta+Shift+S | all honoured |
| Snap window left/right | (Sequoia) Fn+Ctrl+arrows | Win+←/→ | Super+←/→ | Meta+←/→ | Super+←/→, plus drag-to-edge snapping |
| Maximise / restore | double-click title / green button | Win+↑/↓ | Super+↑/↓ | Meta+PgUp | Super+↑/↓ |
| Virtual desktops | Ctrl+←/→ | Win+Ctrl+←/→ | Super+PgUp/PgDn | Ctrl+F1..F4 | profile's keys; Ctrl+Super+←/→ always |
| Task manager | Cmd+Opt+Esc | Ctrl+Shift+Esc | (System Monitor) | Ctrl+Esc | Ctrl+Shift+Esc and Cmd+Opt+Esc |
| Emoji picker | Ctrl+Cmd+Space | Win+. | Super+. | Meta+. | Super+. and Ctrl+Cmd+Space |

## Window management
| Habit | macOS | Windows | GNOME | KDE | EggOS plan |
|-------|-------|---------|-------|-----|------------|
| Window controls | left, close/min/zoom (traffic lights) | right, min/max/close | right, close only by default | right, min/max/close | side and set follow the profile |
| Menus | global menu bar | in-window | in-window / header-bar | in-window (global optional) | in-window by default; global menu bar in macOS profile |
| Taskbar / dock | Dock, bottom | taskbar, bottom, centred (11) | dash in Activities | panel, bottom | one shell component, styled per profile |
| Overview | Mission Control (F3, 3-finger up) | Task View (Win+Tab) | Activities (Super) | Overview (Meta+W) | one overview, all gestures and keys |
| Touchpad gestures | 3/4-finger swipes, pinch | 3/4-finger swipes | 3-finger swipes | 3/4-finger swipes | same gesture set as user's profile |

## File locations
| Concept | macOS | Windows | Linux (XDG) | EggOS plan |
|---------|-------|---------|-------------|------------|
| Home | `/Users/<name>` | `C:\Users\<name>` | `/home/<name>` | `/home/<name>`; `/Users` → `/home` alias; compatibility layers map `C:\Users` and `/Users` |
| Documents, Downloads, Desktop, Pictures, Music, Videos | `~/Documents` … | `%USERPROFILE%\Documents` … | XDG user dirs | XDG user dirs, same English names on every profile |
| Apps | `/Applications` | `C:\Program Files` | `/usr/share/applications` | one app catalogue; compatibility layers see their native path |
| Trash | `~/.Trash` | Recycle Bin | `~/.local/share/Trash` (freedesktop spec) | freedesktop Trash, shown as "Trash" or "Recycle Bin" by profile |
| Removable drives | `/Volumes` | drive letters | `/run/media/<user>` | `/run/media/<user>`; shown as drives in the file manager |

## Settings
Users search for the setting rather than navigate. EggOS Settings must have: instant search with
synonyms across platforms (principle 3), the same top-level areas users know (Network, Bluetooth,
Displays, Sound, Notifications, Appearance, Privacy & Security, Users, Apps, Keyboard, Mouse &
Touchpad, Accessibility, Updates, About), and every setting reachable by an AI agent through the
AI-native interface (D3) with the same permissions.

## Accessibility (first desktop milestone, not later)
Screen reader with the familiar toggles (Cmd+F5 VoiceOver, Win+Ctrl+Enter Narrator,
Super+Alt+S Orca), full keyboard navigation, display scaling per monitor, high contrast, reduced
motion, sticky/slow keys, live captions later.

## Open questions (for the owner, when the desktop milestone gets close)
- Default profile when the user skips first-run setup.
- Whether to ship a global menu bar outside the macOS profile.
