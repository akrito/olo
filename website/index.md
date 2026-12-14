# Olo Desktop

A Linux desktop in the spirit of BeOS. A Wayland window server and 24 native apps, all written in Rust on one shared kit. No background polling, no wasted frames, and every window is directly readable by AI agents.

Beta, for Fedora 44 and 45 on x86_64. Installs beside GNOME without changing
it. MIT License. Source: <https://github.com/benmyles/olo>

New to Olo? The **User's Guide to Olo** walks through the whole desktop in
six chapters, a manual in the manner of the boxed software of the 1990s. On
the page it opens as a book (from the desktop's User's Guide icon, the hero,
or Deskbar; `#manual`, `#manual/p-7` and `#manual/ch-3` open it at a page or
a chapter). For agents it is Markdown: [assets/manual.md](assets/manual.md).

## The desktop

Olo builds on BeOS's windowing model (yellow window tabs, Deskbar, Tracker's
spatial folders, a menu bar in every window) with built-in tools for coding
agents and remote hosts, seven tiling layouts, five looks, and in-place
upgrades that keep every window open.

- **The tab.** Every window puts its title on a top-left tab, highlighted yellow
  when active. Fan Out (⌃⌘/) lines all tabs up side by side so none stay hidden.
- **A menu bar in every window.** Like BeOS, each window keeps its own menus
  right above its content.
- **Olo Agent Armada**: persistent multi-agent fleets (`claude`, `codex`, `agy`, `pi`), verified resume, fork safety, daemon jobs, remote Token Pool, and remote Agent Screens (on Olo Desktop and any Linux Wayland x86_64 desktop).
- **Deskbar**: the Olo menu, the clock with your next events, the tray,
  live meters, and this workspace's windows.
- **Tracker**: spatial folders, Quick Look for pictures, PDFs, video and
  archives.
- **The command palette (⌘Space)**: search apps, the active window's menu
  commands, individual settings, open windows, Agent Armada lanes, passwords,
  calendar events, and calculations, ranked by a small model trained locally on
  your choices.
- **Seven tiling layouts**: Main and Stack, Halves, Columns, Rows, Grid,
  Spiral and Scrolling, per workspace, or floating windows.

## Two readers: everything you can see, an agent can read

Every Olo window has a tree of named controls and their screen coordinates.
Agents inspect and drive them by name via the CLI on a screen of their own
(Agent Screens), without touching your pointer or guessing from pixels.

```
$ olo-screen tree agent
window 1 "DeskCalc" (olo.deskcalc) focused
  Window "DeskCalc" at 53,66 266x238
    Button "7" at 69,134 42x34
    …
    Button "=" at 213,254 42x34
    TextInput "Expression" value="1000/120" at 75,82 222x36 focused
$ olo-screen click agent --role Button --name "="
$ olo-screen tree agent --role TextInput
    TextInput "Expression" value="8.33333333333333" at 75,82 222x36
```

1000 ÷ 120 = 8.3: the budget every frame in Olo is measured against, in
milliseconds, at 120 Hz.

The tree covers Olo's widgets, web page text and fields, and GTK and Qt
windows. Watch any agent's screen live and take control with ⌘K. Remote agents
can run software-rendered screens without a GPU or root access; idle screens
use near-zero CPU.

## Agents

Run Claude Code, Codex, Antigravity, and Pi locally or on remote Linux hosts, with persistent agent trees, verified resume, fork safety, structured approvals, daemon-owned jobs, shared project vaults, pooled quotas, and headless Agent Screens.

- **Olo Agent Armada** (`olo-armada`, `olo-armadad`, `oa` CLI): persistent multi-user agent trees on local or remote Linux hosts for Claude Code (`claude`), Codex (`codex`, including GPT 6.3 Astra), Antigravity (`agy`), and Pi (`pi`). Connects via in-memory `op://` SSH keys (Olo Passwords or 1Password) over CNSA 2.0 QUIC, and includes a shared project Vault of passwords and SSH keys typed directly into Agent Screens, Token Pool and provider switching with automatic resume, and remote Host Agent Screens.

  Standalone single-file downloads (no Olo Desktop required):
  - Its own page (what it is, with pictures; it can be used without Olo): <https://olo-desktop.com/armada>
  - Linux Wayland (x86_64 AppImage): <https://github.com/benmyles/olo/releases/latest/download/Olo-Agent-Armada-x86_64.AppImage>. Needs x86_64 Linux, Wayland, and glibc 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40).
  - Linux Host Daemon (`olo-armadad` / `oa`): <https://github.com/benmyles/olo/releases/latest/download/olo-armadad-linux-x86_64> & <https://github.com/benmyles/olo/releases/latest/download/oa-linux-x86_64> (arm64 hosts: <https://github.com/benmyles/olo/releases/latest/download/olo-armadad-linux-aarch64> & <https://github.com/benmyles/olo/releases/latest/download/oa-linux-aarch64>)

  ```
  $ oa tree up website --stagger-ms 2000
  $ oa watch website --role lead --json
  $ oa pool status --json
  $ oa screen start qa-desktop --assign qa
  ```

- **Agent Screens**: a 120 Hz desktop for each agent, with its own session bus
  and Chrome profile. Watch live, scrub back, export an MP4, and take control,
  plus remote host screens managed directly inside Olo Agent Armada.
- **Token Pool**: pool Claude and ChatGPT subscriptions across Claude Code and
  Codex, spending whichever quota expires soonest while respecting per-model
  limits; remote hosts run their own pools managed inside Olo Agent Armada.
- **Terminal**: shells survive reloads and upgrades, with repository tab groups,
  Git worktrees, pull request badges, Keep It Going, and Auto Approve.
- **Multi-user `op://` security**: connect with shared team SSH keys or per-user verified SSH keys stored in Olo Passwords or 1Password (`op://VAULT/ITEM`), plus `oa screen paste-secret`, which types a person's password into a screen and nowhere else.
- **Integrations**: manage Google, Fastmail, CalDAV, GitHub, and Telegram
  accounts in one place; when you add a Google account, Claude Code sets up the
  Google Cloud app for you on an Agent Screen you can watch.

## Measured: no wasted work at rest

Olo avoids background polling and skips drawing frames when nothing has changed.
Performance work is measured on release builds and recorded in the commit log.

| Before → after | What | Commit |
|---|---|---|
| 4 to 10 → 0 | Idle Calendar frames per 10 s (now 0.0% CPU, 0 wakeups/s; 0.71 ms per frame stepping through months) | [a5e17ca28](https://github.com/benmyles/olo/commit/a5e17ca28) |
| 1.9% → 0.1% | Idle Agent Screen CPU (wakeups fell from 90/s to 8/s; 37–42 ms from click to first new frame) | [281482885](https://github.com/benmyles/olo/commit/281482885) |
| 200 → 0 | Unchanged chart redraws per 10 s (CPU dropped from 8.60% to 0.90%) | [6069d2d5f](https://github.com/benmyles/olo/commit/6069d2d5f) |
| 244 → 44 MiB | GPU memory for a full-screen 5K window after 30 s unfocused (restores in 1.4–3.1 ms) | [965bdefd3](https://github.com/benmyles/olo/commit/965bdefd3) |
| 3.9% → ~0 | Idle command palette CPU watching 36,873 folders | [7c02d4d12](https://github.com/benmyles/olo/commit/7c02d4d12) |

## Apps

Twenty-four native apps, plus Preferences and Notifications, all on one kit. On
the page, each opens its Get Info window with a native-resolution screenshot on
demo data and details.

- **Olo Agent Armada**: Persistent multi-user agent trees (`claude`, `codex`, `agy`, `pi`), verified resume, fork safety, daemon jobs, remote Host Token Pool, and remote Host Agent Screens (on Olo Desktop and any Linux Wayland x86_64 desktop).
- **Terminal**: Shells that outlive upgrades, tab groups and worktrees, pull request badges, Keep It Going and Auto Approve.
- **Agent Screens**: Headless desktops for agents at 120 Hz: watch live, take control, scrub the history, export video.
- **Token Pool**: Claude and ChatGPT subscriptions pooled across Claude Code and Codex, here and on your hosts.
- **Tracker**: The desktop and spatial folders: Icon, List and Column views, Quick Look, and archives.
- **StyledEdit**: Styled text, Markdown and code, tables, pictures, spelling and print; .docx, .odt, .rtf and PDF out.
- **Viewer**: Pictures with OCR text you can select, PDFs you can fill and sign, slide decks, and video decoded on the GPU.
- **DeskCalc**: BeOS-style desk calculator with scientific keys.
- **Calendar**: Google, Fastmail and CalDAV in one: day, week, month and agenda, invitations, and drafts that wait for your click.
- **To-Do**: Task lists as .ics: Today, Upcoming, Kanban boards, reminders, and quick entry from the palette.
- **Passwords**: An encrypted vault with passkeys, one-time codes and SSH keys, a drop-in op command, and sharing with agents' screens.
- **Phone**: Your iPhone or Android phone over Bluetooth, nothing installed on it: messages, contacts, calls and music.
- **Telegram**: A Telegram client written in Rust: folders, forums, voice notes, stickers and replies from a notification.
- **Weather**: Forty-four forecast layers, timelines down to the cloud base, and an assistant that marks the hours that suit you.
- **Screenshot**: The screen, a window or a region, a colour picker, and recordings in H.264 or AV1 that take only changed frames.
- **Activity Monitor**: Processes, the supervisor, every engine of every GPU, sensors, fans and battery, with graphs you can click back through.
- **Olo Doctor**: System health checks ranked by severity, with one-click fixes.
- **OS Updates**: Fedora's updates through DNF5, with advisories and changelogs, offline updates, Undo and version upgrades.
- **Log Viewer**: The systemd journal and agents' screens' logs, live, with a query language and Show in Context.
- **DriveSetup**: Disks and partitions: LUKS, format, resize, write an image and benchmark.
- **DiskUsage**: Where the space went, as a sunburst, with a Collector and an undoable Trash.
- **DiskBackup**: Continuous, versioned, deduplicated and encrypted backups to a folder or Google Drive, with Older Versions in Tracker.
- **Speed Test**: Download, upload, and latency under load, alongside Linux kernel TCP stats.
- **Kache**: A dashboard for Rust's build cache showing hourly hit rates and miss causes.

Google Chrome and Slack come set up to run as Wayland programs.

## Looks

Five classic looks (Classic, Platinum, BeOS, AmigaOS, Aqua) and twenty-three
colour schemes, in light, dark and night; pixel-exact at 1×, 1.25×, 1.5×,
1.75× and 2×.

Six icon sets, each look's own and one for any look: Classic (after BeOS:
glossy, bright and friendly), Platinum (after Mac OS 9: black outlines,
lilac greys), BeOS (as R5 drew them: flat faces in its 8-bit colours),
AmigaOS (as Workbench drew them: a screen's sixteen pens), Aqua (shinier and
bluer, with soft outlines) and Flat (front-facing icons with solid fills and no
outlines). Colour schemes use Classic's icons.

## Install

On a stock Fedora 44 or 45 Workstation (x86_64):

```sh
curl -LO https://github.com/benmyles/olo/releases/latest/download/olo-installer-x86_64
chmod +x olo-installer-x86_64 && ./olo-installer-x86_64
```

Or download the Installer itself:
<https://github.com/benmyles/olo/releases/latest/download/olo-installer-x86_64>.
Agree, then Begin; log out and choose Olo (GNOME stays installed); upgrade
from Deskbar's tray, in place. From source (Fedora 44 or 45, x86_64 or
aarch64):

```sh
git clone https://github.com/benmyles/olo && cd olo && tools/setup.sh
```

Olo is beta software, developed and tested mainly on a Lenovo ThinkPad P1
Gen 9 running Fedora 44 and 45. The `olo-hardware` skill lets your coding agent
inspect your machine and add support for your hardware.

## The User's Guide

*User's Guide to Olo*, First Edition, November 2026: thirty printed pages
with pictures of Olo at their own size. The whole of it, as Markdown:
[assets/manual.md](assets/manual.md); as a page of its own (every page, one
after another): [assets/manual.html](assets/manual.html).

1. **First Steps on Your Olo Desktop** (page 6): the desktop at a glance;
   windows, tabs and menus; the command palette; workspaces, tiling and your
   keyboard.
2. **Files, Folders and Finding Things** (page 10): Tracker and Find; Quick
   Look, Viewer and archives; DiskUsage, DiskBackup and DriveSetup.
3. **Terminals, Remote Machines and Coding Agents** (page 14): Terminal and
   Olo Agent Armada (`claude`, `codex`, `agy`, `pi`); persistent agent trees,
   Agent Screens and Token Pool.
4. **Everyday Tools and Your Phone** (page 18): StyledEdit, Calendar and
   To-Do; Passwords, Telegram and Phone; Weather, Screenshot and the toolbox.
5. **Making Olo Yours** (page 22): looks, colour schemes and icon sets;
   light, dark and night; displays and sound; upgrades, Olo Doctor and Olo
   Rescue.
6. **Quick Reference** (page 26): two shortcut cards, two readers, the
   index and the colophon.

## More

- [The User's Guide to Olo](assets/manual.md): the whole desktop, chapter by chapter
- [The Olo Book](https://github.com/benmyles/olo/blob/main/docs/OLO-BOOK.md): how the kits work
- [Hacking](https://github.com/benmyles/olo/blob/main/docs/HACKING.md)
- [The brand](https://github.com/benmyles/olo/blob/main/docs/BRAND.md)
- [Releases](https://github.com/benmyles/olo/releases)

Sponsored by [ShiftUp](https://shiftupai.com/).
