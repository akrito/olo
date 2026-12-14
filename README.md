<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/static/brand/olo-logo-on-dark.png">
    <img src="website/static/brand/olo-logo.png" alt="Olo Desktop" width="420">
  </picture>
</p>

<p align="center"><b>A Linux desktop<br>in the spirit of BeOS.</b></p>

<p align="center"><a href="#install">Install</a>&nbsp;· <a href="#contents">Contents</a>&nbsp;· <a href="https://olo-desktop.com/assets/manual.html">User’s Guide</a>&nbsp;· <a href="docs/HACKING.md">Hacking</a></p>

Olo is a Wayland window server and 25 native apps written in Rust on one shared kit. It builds on BeOS’s core windowing layout (yellow window tabs, Deskbar, spatial folders in Tracker, and a menu bar inside every window) and adds built-in tools for coding agents, remote servers, and pooled API quotas through **Olo Agent Armada**, **Agent Screens**, and **Token Pool**. Apps skip drawing when nothing on screen has changed, and upgrades normally happen in place while your windows stay open.

The full manual is the [User’s Guide to Olo](https://olo-desktop.com/assets/manual.html) on [olo&#8209;desktop.com](https://olo-desktop.com), also here as Markdown for agents ([website/assets/manual.md](website/assets/manual.md)).

## Install

Olo installs beside Fedora’s GNOME without changing it.

### What You Need

- **Fedora Workstation 44 or newer,** on `x86_64`, or **Arch Linux or CachyOS** (see [On Arch Linux and CachyOS](#on-arch-linux-and-cachyos))
- **9&nbsp;GiB free** in your home folder (about 9.7&nbsp;GB)
- **A graphics card that draws in 3D** (in a virtual machine, a virtual GPU with 3D: Olo doesn’t fall back to drawing in software as GNOME does)
- **Your own account:** run the Installer as yourself, not as `root`

`--console` runs the Installer in the terminal, for a minimal or headless Fedora (its other options are below). On an atomic Fedora such as Silverblue, or on an `aarch64` computer, build Olo from source ([Building from Source and Hacking](#building-from-source-and-hacking)).

### Installing on Fedora

Download `olo-installer-x86_64` from the [latest release](https://github.com/benmyles/olo/releases/latest), make it executable and run it. Or, in a terminal:

```text
curl -LO \
    https://github.com/benmyles/olo/releases/latest/download/olo-installer-x86_64
chmod +x olo-installer-x86_64 && ./olo-installer-x86_64
```

1. **Agree to the licence, then click Begin.** Read the MIT licence and click **Agree**. Open **More Options** if you also want Olo’s own login screen, its boot splash or the RPM Fusion repositories, then click **Begin**.

2. **Give your password once.** The Installer checks the computer, installs what Olo needs from Fedora, downloads Olo and checks it, and puts it in your home folder (`~/.local`). **Stop** asks it to pause at the next step that can stop; **Begin** picks up where it left off.

3. **Log out and choose Olo.** Click **Log Out** (or **Restart**, if you added Olo’s login screen or boot splash). **Olo Desktop** is your session from the next login; if it isn’t, choose it at the login screen.

4. **Upgrade from Deskbar’s tray.** Inside Olo, Deskbar offers each new release in its tray; its **Upgrade** installs it in place ([Security, Login, Upgrades and Olo Rescue](#security-login-upgrades-and-olo-rescue)).

> **Note: What the Installer does**\
> It asks for your password through polkit (`sudo` in the terminal), installs Fedora’s packages through PackageKit (putting PackageKit in place first with `dnf` on a minimal Fedora), checks the SHA-256 sums of what it downloads, adds Olo to the login screen’s menu and installs its udev rules. Beside Olo’s programs it puts `op`, `pbcopy` and `pbpaste` where those names are free, and always the same three with `olo-` before them. Run it again later to bring everything up to date, keeping what you chose.

In the terminal, the Installer has these options:

- `--console`: run in the terminal (on a minimal or headless Fedora; type `agree` for the licence)
- `--login-screen`, `--boot-splash` and `--rpm-fusion`: More Options’ choices
- `--yes`: agree and begin by itself

With no login screen installed at all, Olo’s own is chosen for you.

### On Arch Linux and CachyOS

The same Installer runs on Arch Linux and systems built from it, such as CachyOS and EndeavourOS. It installs what Olo needs by Arch’s package names with `pacman` and adds Olo to your login screen’s session menu (SDDM’s, on CachyOS). Olo’s own login screen and boot splash are offered as on Fedora, made with Arch’s tools (`mkinitcpio`, and GRUB’s or Limine’s settings); RPM Fusion is Fedora’s and isn’t needed. Olo Doctor offers the same fixes it does on Fedora. OS Updates reads pacman’s own files there, updates with `pacman`, and adds a Maintenance section for what CachyOS’s updater does after an update: Arch’s news, `.pacnew` files, packages nothing needs, the package cache and services to restart.

### Download Olo Agent Armada (Standalone Linux AppImage)

You don’t need Olo Desktop to run **Olo Agent Armada**. Download the standalone Linux Wayland AppImage, with bundled fonts, icons, `libghostty-vt`, and native `op` CLI integration (Olo Passwords or 1Password):

- [**Download for Linux Wayland (x86_64 AppImage)**](https://github.com/benmyles/olo/releases/latest/download/Olo-Agent-Armada-x86_64.AppImage) (`Olo-Agent-Armada-x86_64.AppImage`). Needs x86_64 Linux, Wayland, and glibc 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40).
- [**Download Host Daemon & `oa` CLI (Linux x86_64)**](https://github.com/benmyles/olo/releases/latest/download/olo-armadad-linux-x86_64) ([`oa-linux-x86_64`](https://github.com/benmyles/olo/releases/latest/download/oa-linux-x86_64)), and for arm64 hosts: [`olo-armadad-linux-aarch64`](https://github.com/benmyles/olo/releases/latest/download/olo-armadad-linux-aarch64), [`oa-linux-aarch64`](https://github.com/benmyles/olo/releases/latest/download/oa-linux-aarch64). Each is a single static binary for x86_64 or arm64 Linux.

### Beta Software and Going Back

Olo is beta software, developed and tested mainly on a Lenovo ThinkPad P1 Gen&nbsp;9 running Fedora 44 and 45. On untested hardware, expect rough edges like unmapped function keys, untuned touchpads, or missing display modes. Menus and labels may still shift between releases. Use the `olo-hardware` skill with your coding agent to add support for your machine ([Your Hardware](#your-hardware)).

To go back, log out and choose **GNOME** at the login screen (on Workstation, or wherever GNOME is installed).

## Contents

- [Install](#install)
- [Chapter 1. First Steps on Your Olo Desktop](#chapter-1-first-steps-on-your-olo-desktop): Deskbar, the yellow tab, the command palette and seven tiling&nbsp;layouts
- [Chapter 2. Files, Folders and Finding Things](#chapter-2-files-folders-and-finding-things): Tracker, previews, disks and&nbsp;backups
- [Chapter 3. Terminals, Remote Machines and Coding Agents](#chapter-3-terminals-remote-machines-and-coding-agents): Terminal, Olo Agent Armada, persistent agent trees, Agent Screens and Token&nbsp;Pool
- [Chapter 4. Everyday Tools and Your Phone](#chapter-4-everyday-tools-and-your-phone): writing, mail, planning, passwords, your phone and the&nbsp;toolbox
- [Chapter 5. Making Olo Yours](#chapter-5-making-olo-yours): looks, night light, displays and keeping Olo&nbsp;healthy
- [Measured](#measured)&nbsp;· [Your Hardware](#your-hardware)&nbsp;· [Building from Source and Hacking](#building-from-source-and-hacking)&nbsp;· [Wallpapers](#wallpapers)&nbsp;· [The Brand](#the-brand)&nbsp;· [Licence](#licence)

## Chapter 1. First Steps on Your Olo Desktop

This chapter covers the basics of Olo’s desktop: **Deskbar** in the top-right corner, yellow tabs on active windows, the **command palette** (<kbd>⌘Space</kbd>), and seven per-workspace tiling layouts.

Olo comes with the Mac keyboard profile, so its keys are written as a Mac’s:

> <kbd>⌘</kbd> Command, the Super key (the one with the Windows logo on most PC keyboards)&nbsp;· <kbd>⌃</kbd> Control (Caps Lock is a second one)&nbsp;· <kbd>⌥</kbd> Option, the Alt key&nbsp;· <kbd>⇧</kbd>&nbsp;Shift

Prefer Windows or BeOS keys? Open **Preferences&nbsp;▸ Keyboard** to switch profiles, keep a profile of your own with **Save As…**, change any key under **Shortcuts** or have a single tap of Command open the command palette. Press <kbd>⇧⌘/</kbd> at any time for a live sheet of the desktop’s keys and the front app’s.

**In This Chapter**

- [The Desktop at a Glance and Deskbar](#the-desktop-at-a-glance-and-deskbar)
- [Windows, Tabs and Menus](#windows-tabs-and-menus)
- [The Command Palette, Keyboard Hints and Emoji Picker](#the-command-palette-keyboard-hints-and-emoji-picker)
- [Workspaces, Overview, Twitcher and Seven Tiling Layouts](#workspaces-overview-twitcher-and-seven-tiling-layouts)

> **Try This: Launch your first app**
>
> 1. Press <kbd>⌘Space</kbd> to open the command palette.
> 2. Type `trac` for **Tracker**.
> 3. Press <kbd>Return</kbd>. Your first window opens straight&nbsp;away.

### The Desktop at a Glance and Deskbar

The desktop itself belongs to **Tracker**, holding your disks, your Home folder and any files you keep within&nbsp;reach.

At the top right of every display sits **Deskbar**. From the top down it holds the **Olo** menu (every app, and any AppImages in `~/AppImages`), a clock showing your next Calendar events, the tray, any live meters and App Glances you choose, then each workspace’s open windows. The tray carries upgrades, screen recording, DiskBackup, AirPlay, Agent Screens, Ethernet and Wi&#8209;Fi (with captive-portal sign-in), battery, volume, notifications, Caffeinated, Approve Without Asking, **Olo Doctor** and other programs’ tray icons.

Pin live meters into Deskbar for processors, memory, GPUs, disks, network, temperatures, battery power and Token Pool quotas, and **App Glances** for Notifications, Weather, Calendar, Mail, To-Do and Kache. Hover over a processor, memory, GPU, network or disk meter to see the processes using it most (up to five). Need the whole width of the screen? <kbd>⌃⌘D</kbd> folds Deskbar into its corner so tiled windows take its room; press it again to bring it&nbsp;back.

### Windows, Tabs and Menus

Every Olo window puts its title on a tab along its top edge, yellow on the active window and grey on the rest, with a close box at the left and a zoom box at the right. (A program that draws its own title bar, as some GTK ones do, keeps it.) Double-click a tab to roll the window up to its tab alone. Windows can share one tab bar as a group, and an app’s window keeps its own menu bar right above its content (a dialog, or the full-screen Installer, has&nbsp;none).

To tidy a busy desk, **Fan Out** sets every window’s tab side by side, **Cascade** stacks the windows in order and **Undo** takes the arrangement&nbsp;back.

| Keys | What they do |
| :-- | :-- |
| <kbd>⌃⌘/</kbd> | Fan Out |
| <kbd>⌃⌘\\</kbd> | Cascade |
| <kbd>⌃⌘Z</kbd> | Undo the arrangement |
| <kbd>⌃⌘M</kbd> | Roll the window up |
| <kbd>⌘M</kbd> | Hide the window |
| <kbd>⌘H</kbd> | Hide the app |
| <kbd>⌘F3</kbd> | Show the desktop |
| <kbd>⌃Tab</kbd> | The next window in the group |

### The Command Palette, Keyboard Hints and Emoji Picker

Press <kbd>⌘Space</kbd> for the **command palette**. Type to search apps, the front app’s menu commands, the desktop’s shortcuts, single **Preferences** settings (it opens the panel and spotlights the control), open windows, **Passwords** items, **Calendar** events, **To-Do** items, file paths and live sums. Type `todo` and a task to capture it, `/ask` to ask an AI model (it knows your Terminal’s folder and selection) or `/ws` to search the web. A tiny model, run on your computer’s own processors and trained on what you choose, ranks what it&nbsp;offers.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/olo-palette-term-dark.png">
    <img src="docs/img/olo-palette-term.png" width="673" alt="The command palette with term typed in its field, its answers in a list: the running Terminal window in shop-web, the Terminal app, its Preferences panel and single settings in it, each with where it is">
  </picture>
  <br>
  <sub><b>Figure 1-1.</b> The command palette answering&nbsp;“term”</sub>
</p>

**Keyboard hints** pick a control without the mouse. Tick **Press Control twice for keyboard hints** in **Preferences&nbsp;▸ Keyboard&nbsp;▸ Typing**: then, at Control pressed twice, yellow letters cover the front window’s controls and the other windows’ tabs. Type one to pick it. Where there are more than 26, a letter opens a group of them, so a control among many, or in a window behind, takes more than one&nbsp;letter. The **Emoji Picker** <kbd>⌃⌘Space</kbd> has every emoji of Unicode 18, and suggests some for words you give it with&nbsp;<kbd>⌘↩</kbd>.

### Workspaces, Overview, Twitcher and Seven Tiling Layouts

Each display keeps its own workspaces (**Preferences&nbsp;▸ Workspaces**). The **Overview** shows them all at once, with a letter on each window to jump to it, and **Twitcher** steps through the windows and apps.

| Keys | What they do |
| :-- | :-- |
| <kbd>⌃←</kbd> <kbd>⌃→</kbd> | The workspace to the left, to the right |
| <kbd>⌃1</kbd> to <kbd>⌃9</kbd> | Go to a workspace |
| <kbd>⇧</kbd> with them | Take the active window along |
| <kbd>⌃↑</kbd> | The Overview |
| <kbd>⌘Tab</kbd> | Twitcher |
| <kbd>⌥Tab</kbd> | The apps on the workspaces showing |
| <kbd>⌘\`</kbd> | The front app’s windows |

In Deskbar’s tray, each workspace chooses how its windows behave: **Standard** (they stay where you put them), **Focus** (one zoomed window at a time) or **Auto-Tiling**, in seven layouts: **Main and Stack**, **Halves**, **Columns**, **Rows**, **Grid**, **Spiral** and **Scrolling**. Tiles resize together as you drag the edge between them; auto-tiling has a scratchpad, and an app can always float, always open on a workspace of its own or always take one place (the window menu’s&nbsp;**Pin**).

In any mode, tile a window by hand. Every Olo window that tiles fits a quarter or a third of the screen (alerts, dialogs and windows of a fixed size float&nbsp;instead).

| Keys | What they do |
| :-- | :-- |
| <kbd>⌃⌥←</kbd> <kbd>⌃⌥→</kbd> | The left or right half |
| <kbd>⌃⌥</kbd> with <kbd>U</kbd> <kbd>I</kbd> <kbd>J</kbd> <kbd>K</kbd> | A quarter |
| <kbd>⌃⌥</kbd> with <kbd>D</kbd> <kbd>F</kbd> <kbd>G</kbd> | A third |
| <kbd>⌃⌥Return</kbd> | Zoom |
| <kbd>⌃⌥⌫</kbd> | Back to its own size |
| <kbd>⌃⌥⌘O</kbd> | Focus mode |
| <kbd>⌃⌥⌘T</kbd> | Auto-Tiling |
| <kbd>⌃⌥⌘Space</kbd> | The next layout |
| <kbd>⌃⌥⌘</kbd> with <kbd>H</kbd> <kbd>J</kbd> <kbd>K</kbd> <kbd>L</kbd> | From tile to tile |

> **Tip: Pick any button by key**\
> Tick **Press Control twice for keyboard hints** in **Preferences&nbsp;▸ Keyboard&nbsp;▸ Typing**, then press Control twice. Type a yellow letter to pick its control, or press <kbd>Esc</kbd> to clear&nbsp;them.

<p align="right"><a href="#contents">↑ Contents</a></p>

## Chapter 2. Files, Folders and Finding Things

**Tracker** manages the desktop and every folder you open, whether on your local disk or inside an archive. Beside it come instant previews in **Quick Look**, the **Viewer** (for pictures, PDFs and video) and three tools to see where space went, partition drives and keep encrypted&nbsp;backups.

**In This Chapter**

- [Working in Tracker and Find](#working-in-tracker-and-find)
- [Quick Look, Viewer and Archives](#quick-look-viewer-and-archives)
- [Disks, Space and Backups](#disks-space-and-backups)

> **Note: Folders keep their views**\
> Tracker remembers each folder’s sort order and column widths by its path, in Olo’s own state files, where BeOS kept them inside the folder itself. Sort Downloads by name and Music by date; each stays that way, in any&nbsp;window.

### Working in Tracker and Find

Open a folder from the desktop and Tracker gives it a window of its own, or brings its window to the front if it has one. Open a folder inside that window and it goes there in place; **Back** <kbd>⌘[</kbd> and **Forward** <kbd>⌘]</kbd>, or your mouse’s side buttons, retrace your steps. Prefer a separate window? Right-click the folder and choose **Open in New&nbsp;Window**.

Four views suit four kinds of work: **Icon**, **Mini Icon**, **List** and **Column**, <kbd>⌘1</kbd> to <kbd>⌘4</kbd>. Set the default view under **Preferences&nbsp;▸ Tracker**, or press <kbd>⇧⌘G</kbd> (**Go to File or Folder**) to jump directly to any&nbsp;path.

| Keys | What they do |
| :-- | :-- |
| <kbd>⇧⌘N</kbd> | New Folder |
| <kbd>⌘N</kbd> | New Window |
| <kbd>⌘↑</kbd> | Open Parent |
| <kbd>⌘I</kbd> | Get Info |
| <kbd>⌘E</kbd> | Edit Name |
| <kbd>⌘⌫</kbd> | Move to Trash |

To search across your files from anywhere, press <kbd>⌥⌘Space</kbd> for **Find**. Search by name, by contents or by both; results come in as they are found. A search ignores letter case unless you type a capital, and passes over hidden and git-ignored files unless you ask for&nbsp;them.

### Quick Look, Viewer and Archives

Choose almost any file in Tracker and press <kbd>⌘Y</kbd> for **Quick Look**. Without starting another program, Olo reads pictures, PDFs, video, audio, formatted documents, spreadsheets and archives in process, so you can look at one at once and close it as&nbsp;quickly.

Double-click a picture, a PDF or a video to open it in the **Viewer**. For pictures it has crop, rotate left and right with <kbd>⌘L</kbd> and <kbd>⌘R</kbd>, flip and resize, and reads the words in any picture on your computer (OCR), so you can drag across them and copy them. In a PDF, fill in forms, sign, search the text or go through it in **Full Screen** <kbd>⌃⌘F</kbd> and **Presentation**. It also opens `.pptx` slide decks, plays audio and plays video at 0.25× to 2×, decoded on the GPU where it can and on the processors where it&nbsp;can’t.

> **Tip: Copy text out of a picture**\
> Open a screenshot or a photograph in the Viewer and drag over its words. The reading is done on your computer: nothing is sent&nbsp;anywhere.

Archives need no helper app either: Tracker opens zip, tar, 7z, RAR, ISO, UDF and cpio archives in a folder window, and makes zip, tar and 7z ones (zip and 7z with a password, if you&nbsp;like).

### Disks, Space and Backups

When space grows tight, open **DiskUsage** from the **Olo** menu. It reads your drive and draws rings of where every megabyte is. Click a ring to step into its folder and the middle to step back out, and drag what you don’t need into the **Collector** at the bottom. From there, **Move to Trash** can be undone; **Delete…** removes the files for&nbsp;good.

Set up **DiskBackup** for automatic backups, hourly unless you choose otherwise (every 15&nbsp;minutes to once a day), versioned, deduplicated (FastCDC and zstd) and encrypted (XChaCha20-Poly1305), to a folder or to Google Drive, sending only the chunks that changed. By default it keeps your Home folder, leaving out caches and what can be built again, and it can check its backups quickly or byte for byte and keep to speed limits. Backed-up files show a green tick in Tracker, and right-clicking one offers **Older Versions…** to bring back an earlier&nbsp;copy.

**DriveSetup** draws each drive and its partitions to scale (through UDisks2), unlocks LUKS volumes, formats and resizes partitions, writes disk images onto USB sticks and benchmarks&nbsp;drives.

<p align="right"><a href="#contents">↑ Contents</a></p>

## Chapter 3. Terminals, Remote Machines and Coding Agents

Olo integrates **Claude Code**, **Codex**, **Antigravity** (`agy`) and **Pi** directly into the desktop. Each agent’s state (working, waiting for approval, retrying capacity, idle or done) shows on its tab, in **Olo Agent Armada**’s live agent tree, in Deskbar and in notifications that take you straight to the agent that needs you, whether it runs on your computer or on a remote&nbsp;server.

**In This Chapter**

- [Terminal](#terminal)
- [Olo Agent Armada: Persistent Multi-Agent Fleets](#olo-agent-armada-persistent-multi-agent-fleets)
- [Agent Screens: Two Readers, One Desktop](#agent-screens-two-readers-one-desktop)
- [Token Pool](#token-pool)
- [Integrations and Desktop AI](#integrations-and-desktop-ai)

> **Tip: Jump to a waiting agent**\
> When several agents are working across a fleet in Olo Agent Armada, agents needing approval or human decisions float clearly with amber status markers and tab counters so you never miss a blocked&nbsp;lane.

### Terminal

For work on your own computer, **Terminal** keeps its shells in a separate service, so reloads and upgrades never close them. It opens your login shell; **Olo Doctor** offers to make that **brush**, a bash-compatible shell written in Rust, whose command suggestions come from a small model run on your&nbsp;computer.

Group tabs by repository or by feature. Make, rename and remove Git worktrees in process (**New Worktree…**), and see each tab’s GitHub pull request and its checks on the tab, asked of GitHub once a minute with a GitHub token (from **Integrations**, the GitHub CLI’s sign-in or `$GH_TOKEN`), every five minutes&nbsp;without. When a command run where nobody is at its terminal needs your password, `olo-sudo` asks you for it in an Olo&nbsp;window.

In **Preferences&nbsp;▸ Terminal**, two settings, both off at first, are for Claude Code and Codex in Terminal: one tells each agent as it starts which repositories and worktrees its tab’s group spans, and one gives it a tool (MCP) to keep its tab’s title saying what it is&nbsp;doing.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/olo-terminal-agents-dark.png">
    <img src="docs/img/olo-terminal-agents.png" width="808" alt="Terminal: the tab group Refunds, its three tabs titled by their coding agents, the front one showing, in part, what Olo Terminal tells its agent: the tab group’s name and the places its tabs are in">
  </picture>
  <br>
  <sub><b>Figure 3-1.</b> A tab group, each tab titled by its coding&nbsp;agent</sub>
</p>

A coding agent’s tab has two helpers in its menu. **Keep It Going** nudges an agent that has sat quiet at its prompt for two minutes (once an hour at most, in your words or the tab’s own, and never into a chooser). **Auto Approve** counts down thirty seconds, with **Stop** beside it, before it answers a permission or folder-trust question; it never approves a plan, and only you turn it on: if an agent asks for it, Olo asks you first, in an alert whose <kbd>Return</kbd> is&nbsp;**Cancel**.

### Olo Agent Armada: Persistent Multi-Agent Fleets

**Olo Agent Armada** (`olo-armada`, `olo-armadad`, and the `oa` CLI) is Olo’s multi-user control plane and desktop client for running persistent agent trees locally or on remote Linux hosts, supporting **Claude Code (`claude`)**, **Codex (`codex`)**, **Antigravity (`agy`)**, **Pi (`pi`)**, and supervised shell commands.

- **Persistent agent trees & verified resume:** Trees, kind templates, worktree lanes, session lineage, and pinned inboxes are stored in an owner-only SQLite WAL database on the host. Resumes back up harness state first, hold the first prompt until the live harness session ID matches, and verify post-prompt step growth so a resume never silently opens an empty session.
- **Fork-safe by design:** Running `/fork` (or `oa agent fork`) opens a clearly badged **`FORK · READ-ONLY`** pane whose tree-mutating commands are blocked by `olo-armadad` until you explicitly click **Adopt Tree** (`oa tree adopt --from-fork`). Peer messages route strictly to the durable tree owner, even when a harness moves the original session headless.
- **Structured approvals, durable `oa watch` & daemon-owned jobs:** Standing approval and question boxes surface with structured commands and explicit mode-change guards (`--allow-mode-change`), transient capacity errors (`503`) stay strictly separate from account quota exhaustion, and daemon-owned jobs with named exclusive locks and counted resource slots (`oa slot set build 4`) survive `/fork` and compaction.
- **Dedicated host account & multi-user `op://` auth:** Olo Agent Armada does not sandbox agents: an agent can do whatever the host account can. Set Up creates a separate `olo-agent-armada` account (`sudo oa setup-host --user olo-agent-armada` at the host) so agents do not share your own user account (`--adopt-user` runs a fleet in your own account in place). Each agent’s run stops cleanly as a unit, and the daemon serves each run on its own sockets (checks against mistakes, not isolation walls). Connect from Olo Desktop or any **Linux Wayland x86_64** desktop (**AppImage**) with an `op://VAULT/ITEM` SSH key reference (resolved in memory via `op` from Olo Passwords or 1Password) over post-quantum **CNSA 2.0 QUIC** (ML-DSA-87 pinned), with shared live trees, per-user saved view profiles, and presence.
- **Shared project Vault:** Store project passwords and SSH keys manually or import them from Olo Passwords or 1Password (`op`), encrypted at rest (`XChaCha20-Poly1305`). Any agent in the project can authenticate `ssh` and `git` with those keys (without exposing private key bytes) and type passwords directly into an agent’s screen (`Fill Password…`, `oa screen fill`) without passing them through a command line, terminal, or transcript.
- **Status, in four views:** Switch between a plain **List**, a four-column drag-and-drop **Board**, **Jobs** (searchable job list with terminal output, re-run, cancel, log export, and host slots/locks), and the **Fleet** map (each agent rendered from above as a ship with sails raised while working and furled when idle, beside a harbour showing the vault, Token Pool, and jobs crane, where every element opens its view).
- **Agent Pins:** Small UI panels agents create from native widgets (stats, progress bars, lists, tables, charts, fields, and buttons) using a view definition and JSON data updates (`oa pin set`, `oa pin data`). Button clicks and form inputs send events back to the agent that created the pin.
- **Files both ways:** Paste or drop files and screenshots into an agent’s terminal (⌘V) to upload them to the agent’s folder on the host with progress and Stop, typing their paths at its prompt. Agents send reports or builds back to you with `oa file send report.pdf --note "…"`.
- **Remote Agent Screens & Olo’s terminal:** When an agent needs a browser or GUI app, it starts a headless Olo desktop on the host (`oa screen start`), which you can watch live with Take Control and history once **Set Up Agent Screens** has installed Olo there. Each agent terminal uses Olo’s terminal engine with full theme support, selection, scrollback, local echo over slow links, and a dedicated message bar underneath that incoming terminal output cannot disturb.
- **Providers tab & auto-resume:** Toggle Token Pool per harness (`Claude Code`, `Codex`, `Pi`), switch direct host accounts (`Antigravity` direct-only), install and sign in to the host’s Token Pool from the app, and let `olo-armadad` roll idle agents over with verified conversation resume.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/olo-agent-armada-dark.png">
    <img src="docs/img/olo-agent-armada.png" width="808" alt="Olo Agent Armada: the tree of agents at the left, and the Status Board’s Fleet view, seen from above: the lead agent a flagship, each agent a ship with what it is doing under its name, the one that waits on another tied to it, and the harbour with the vault, the Token Pool and a crane for jobs">
  </picture>
  <br>
  <sub><b>Figure 3-2.</b> Olo Agent Armada: a tree of agents and its Fleet, one of the Status tab’s four views (with Agent Pins, the Vault, Providers and Agent Screens beside it)</sub>
</p>

```text
oa tree create tree.toml
oa tree up website --stagger-ms 2000
oa watch website --role lead --json
oa job run website landing-gate --lock landing-gate --slot build -- tools/land-batch 4
oa pin set website standup --title "Standup" --view view.json --data data.json
oa pool status --json
oa screen start qa-desktop --assign qa
```

> **Agent Skills:** Every agent a host starts is given Olo Agent Armada's skill (`olo-agent-armada`: the whole of `oa`, and the rules every agent keeps there being no sandbox: never end a process by its name; keep to its own folders), and Agent Screens' (`olo-screens`) where they are set up. The host's daemon puts them where each program reads skills, at each agent's start, where they are missing or older: Claude Code's `~/.claude/skills` (an agent's own `CLAUDE_CONFIG_DIR`'s, where it has one), and the `~/.agents/skills` that Codex, Antigravity and Pi share. The Providers tab says how they stand for each program and has Install Skills; on a host with no daemon, `oa skill install` does the same. Each carries a marker line after its heading (“Kept up to date by Olo”): delete the line and the skill is your own, never written over; delete the skill's folder and it comes back at the next start.

### Agent Screens: Two Readers, One Desktop

Your coding agents are Olo’s second reader. Every Olo window exposes its controls as a tree of named elements with screen coordinates in points (Deskbar, the desktop, and pixels inside images are excluded). An agent reads that tree and acts by name through a documented CLI without touching your pointer or taking your&nbsp;focus.

**Agent Screens** (`olo-screen`) gives each agent a whole Olo desktop of its own, with no display: its own session bus, Chrome profile and, if asked, sound, drawn at most thirty times a second since nobody sits at it. Given a name that a running screen has, `start` refuses it; given the name of a stopped one, it starts that screen again as it was, its history with it. So a script names a screen of its own each time, and stops it however it&nbsp;ends:

```text
n=calc-$(date +%s)-$$
olo-screen start "$n" || exit
trap 'olo-screen stop "$n"' EXIT
olo-screen run "$n" olo-deskcalc
olo-screen wait "$n" \
    --name Expression
olo-screen set "$n" \
    --name Expression '1000÷120'
olo-screen click "$n" \
    --role Button --name =
olo-screen tree "$n"
```

`olo-screen tree` reads Olo’s own windows, Chrome’s pages (frames from other sites, tabs and whether something covers what it would click) and GTK and Qt windows (through AT-SPI). An action waits for the screen to settle, or for its deadline, and answers with what has the keyboard, the windows, the tree as it shows and a picture of it; asked to be quick, it answers with the keyboard alone. Passwords and passkeys can be shared with a screen one item at a time, to read and not to&nbsp;change.

Watch any agent’s screen live (its picture shared from the GPU without a copy where it can be; a screen drawn in software sends copies), press <kbd>⌘K</kbd> to **Take Control** (the agent’s input locked out until you give it back), go back through its **Recorder** and **History**, export video (MP4, encoded on the GPU, or on the processors where there is none) or move windows between your desktop and an agent’s&nbsp;screen.

An agent on a remote host needn’t borrow your desktop for a web page or a graphical app: Olo Agent Armada runs real, headless Olo desktops directly on the remote host (`oa screen start`; Agent Screens, set up from the app) and lets you watch them live, take control, and have a shared password typed into them from Olo Desktop or standalone on Linux Wayland.

### Token Pool

**Token Pool** shares several subscriptions (Claude and ChatGPT) among your coding agents (Claude Code and Codex) in one window of three tabs: **Accounts**, **Activity** and **Machines**. It serves those two only: Antigravity is no longer routed through it (Google’s service doesn’t work through a pool), any Antigravity account left in the vault stays dormant, and starting Token Pool restores Antigravity’s own setup (removing Olo’s files and shell wrappers while leaving edited ones untouched and reporting them) so Antigravity uses its own sign-in again. It spends the quota that runs out soonest first (keeping to the account it is on when another’s runs out within five minutes of it), follows each model’s limits and sends requests just as the agents’ own programs would, from templates it captures from those programs run in a Landlock sandbox. Across an upgrade, new requests go to the new version while those under way go on in the old for up to twenty minutes (one still going then is cut); were the new version unable to start beside the old, new requests would wait while the old one finished, up to ten&nbsp;minutes.

Manage each remote host’s own Token Pool straight from the **Token Pool** tab in Olo Agent Armada (on Olo Desktop or standalone on Linux Wayland) or via `oa pool`. A host’s pool goes on serving agents with your desktop switched off, and Token Pool’s quota bars or heat map can sit in Deskbar&nbsp;too.

### Integrations and Desktop AI

**Preferences&nbsp;▸ Integrations** keeps your accounts in one place, in five&nbsp;tabs:

- **Google:** several accounts, each ticked for what uses it (Mail, Calendar and DiskBackup); adding one has Claude Code make the account’s own Google Cloud app for you, on an agent’s screen you can follow.
- **Fastmail:** Mail and Calendar.
- **CalDAV:** Nextcloud, iCloud or any standard server.
- **GitHub:** the pull request and checks on Terminal’s tabs.
- **Telegram:** its API credentials, and signing in by phone or QR code.

**Preferences&nbsp;▸ AI** turns each of Olo’s AI features on or off and chooses its model (OpenAI’s, through Token Pool) and sets the model and effort Olo starts Claude Code with for a task of its own. AI is in a few places, each one you can turn off: `/ask` in the command palette (it knows your Terminal’s folder and selection), <kbd>⌘↩</kbd> suggestions in the Emoji Picker and the assistants of Weather (marking the hours you ask about on its charts), Calendar and Mail, which draft an event or a reply and change nothing until you&nbsp;click.

<p align="right"><a href="#contents">↑ Contents</a></p>

## Chapter 4. Everyday Tools and Your Phone

Olo ships 25 native apps alongside **Preferences** (29 panels and About) and **Notifications**, all written in Rust on one shared kit so menus, shortcuts, scrolling, and dark mode behave identically across apps. Google Chrome and Slack come configured to run natively on&nbsp;Wayland.

**In This Chapter**

- [Writing, Mail and Planning](#writing-mail-and-planning)
- [Passwords, Your Phone, Telegram and the Web](#passwords-your-phone-telegram-and-the-web)
- [Weather, Screenshot and the Toolbox](#weather-screenshot-and-the-toolbox)
- [Native Desktop Services](#native-desktop-services)

> **Try This: Capture a task anywhere**
>
> 1. Press <kbd>⌘Space</kbd>.
> 2. Type `todo Pick up coffee`.
> 3. Press <kbd>Return</kbd>. The task goes straight to **To-Do**, and you stay where you&nbsp;were.

### Writing, Mail and Planning

**StyledEdit** is for everyday writing: plain text with styles kept in the file’s extended attributes (as BeOS’s StyledEdit kept them), Markdown and highlighted code, tables, pictures, a ruler, Page View, spelling and printing, with <kbd>⌘B</kbd>, <kbd>⌘I</kbd> and <kbd>⌘U</kbd> as you would expect. It opens Word, OpenDocument, RTF and Markdown files, and **File&nbsp;▸ Export** writes PDF, Word, OpenDocument, RTF, Markdown and&nbsp;HTML.

**Mail** brings every Gmail and Fastmail account ticked for it in Integrations into one window: All Inboxes, Unread, Starred, Snoozed, Sent, Drafts, Archive and Trash for all of them together, then each account’s own. It reads and writes mail itself (IMAP and SMTP, in process), shows each conversation whole, opens attachments in Quick Look, takes back a change of flags, a move, a draft or a snooze with **Edit&nbsp;▸ Undo**, and keeps your mail in step with the window shut, counting what’s new in Deskbar’s **Mail**&nbsp;glance.

**Calendar** brings Google, Fastmail and CalDAV calendars into Day, Week, Month and Agenda views, kept as iCalendar without losing anything, so what another calendar wrote comes back as it was. Drag an event to move or resize it, answer invitations, set reminders, or let its assistant draft an event that waits for your click. Your next events show under Deskbar’s clock and in its&nbsp;glance.

**To-Do** keeps your tasks as plain `.ics` files, in Today, Upcoming, All, Done and lists of your own, as a list or a Kanban board, with quick entry in plain words, reminders, attachments, a Deskbar glance and the command palette’s `todo`&nbsp;command.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/olo-todo-dark.png">
    <img src="docs/img/olo-todo.png" width="830" alt="To-Do’s Today, its lists down the left, a task open with its notes">
  </picture>
  <br>
  <sub><b>Figure 4-1.</b> To-Do’s Today, a task&nbsp;open</sub>
</p>

### Passwords, Your Phone, Telegram and the Web

**Passwords** keeps logins, passkeys, one-time codes (scan a QR code to add one) and SSH keys in an encrypted vault on your computer (XChaCha20-Poly1305), and can sync with your 1Password accounts, each change reviewed. It runs an SSH agent for your session, has an `op` command for scripts, and shares a single item with an agent’s screen when you say&nbsp;so.

**Phone** pairs an iPhone or an Android phone over Bluetooth (MAP, PBAP, ANCS and HFP), with nothing installed on the phone and no cloud account between them. Read and answer your text messages, browse your contacts, take calls and control the phone’s music from the desktop. When a sign-in code comes by SMS or by email, Olo sees it and offers it to the browser or agent tab waiting for&nbsp;it.

**Telegram** is a pure-Rust client implementing Telegram’s MTProto protocol: folders, forums, a separate Unknown Senders list, an outbox that outlasts restarts, voice messages recorded as Ogg Opus, Lottie and WebM stickers, and replies straight from a&nbsp;notification.

**Google Chrome** runs through a launcher of Olo’s own, as a Wayland program, keeping itself up to date without root, with Olo’s extension (Passwords, passkeys, cards, and one-time codes from QR codes, SMS and email filled in), a chooser of window for each link, its downloads in Deskbar and Tracker, and its pages’ trees for agents. **Slack** runs in a Chrome app profile of its own with Olo’s notifications (and the sender’s face), a Deskbar badge, outside links in your default browser, **Open in Viewer**, its channels in the command palette and a status that follows&nbsp;yours.

### Weather, Screenshot and the Toolbox

**Weather** draws hour-by-hour forecasts from tomorrow.io in forty-four layers, down to the cloud base and ceiling. Ask its assistant when to go for a run and it marks the best hours on the charts; a forecast can sit in Deskbar&nbsp;too.

**Screenshot** takes the whole screen <kbd>⇧⌘3</kbd>, an area you drag <kbd>⇧⌘4</kbd> or the active window <kbd>⌥Print</kbd>, opens its window of options <kbd>⇧⌘5</kbd>, has a colour picker, and records MP4 video <kbd>⇧⌘6</kbd> of just the frames that changed: as H.264, AV1 or HEVC on the GPU, or as H.264 on the processors where there is&nbsp;none.

The rest of the toolbox:

- **Activity Monitor** <kbd>⌥⌘Esc</kbd>: processes, with their threads, files and memory; the Supervisor, which lowers builds and indexers and points out what spins or leaks; and the processors, memory, disks, network, GPUs, displays, sensors, fans and battery, with graphs you can click back through.
- **Olo Doctor:** looks at drivers, disks, backups and services, ranks what is wrong and what could be better by how much it matters, puts a button beside each finding that has a fix (asking for your password only when clicked) and remembers what you **Ignore**.
- **OS Updates:** Fedora’s updates through DNF5’s service, with advisories, changelogs, updates on restart, Copr and RPM Fusion, **Undo** and upgrades to the next Fedora. On Arch, pacman’s updates, reviewed by pacman before they run, with Arch’s news and a Maintenance section.
- **Log Viewer:** the system journal and Agent Screens’ logs, live, with a query language and **Show in Context**.
- **Speed Test:** download, upload and latency under load against Cloudflare’s servers (four connections each way), with the kernel’s own figures for the connection.
- **Kache:** Rust’s build cache dashboard, with hourly hit rates, miss causes, settings, and a Deskbar glance.
- **DeskCalc:** BeOS’s desk calculator, with scientific keys.
- **Notifications:** banners, an inbox of what came, snoozing and rules for each app.

### Native Desktop Services

Under the apps, Olo has desktop services of its own in Rust rather than GNOME’s: Wayland portals, a keyring (unlocked by your login password) and Secret Service, `dconf` for GTK programs, a polkit agent, AirPods, AirPlay (mirroring and casting) and voice processing for every microphone, with command-line tools beside them: `pbcopy`, `pbpaste`, `op`, `olo-screen` and `olo`. Programs of other toolkits (Chrome, GTK, Qt and Electron) run as Wayland programs and follow Olo’s&nbsp;colours.

<p align="right"><a href="#contents">↑ Contents</a></p>

## Chapter 5. Making Olo Yours

Twenty-nine **Preferences** panels (plus About) cover Appearance, Themes, Deskbar, Display, Network, Bluetooth, Phone, Integrations, AI, Performance, Security, and Language & Region, and changes apply immediately (Passwords’ SSH agent may wait for your next login). Use the command palette to jump straight to any setting without remembering which panel holds&nbsp;it.

**In This Chapter**

- [Looks, Colour Schemes and Icon Sets](#looks-colour-schemes-and-icon-sets)
- [Light, Dark and Night; Displays and Sound](#light-dark-and-night-displays-and-sound)
- [Security, Login, Upgrades and Olo Rescue](#security-login-upgrades-and-olo-rescue)

> **Try This: Spotlight a setting**
>
> 1. Press <kbd>⌘Space</kbd>.
> 2. Type `night`.
> 3. Press <kbd>Return</kbd>. Olo opens **Preferences&nbsp;▸ Appearance** and highlights **Night&nbsp;Mode**.

### Looks, Colour Schemes and Icon Sets

Open **Preferences&nbsp;▸ Themes** to change the look of the whole desktop with one click. Olo has twenty-eight themes: five classic looks, each with its own window frames, icons and 4K wallpaper (**Classic**, after BeOS and Olo’s own; **Platinum**, after Mac OS 9; **BeOS**, R5’s palette and icons; **AmigaOS**, Workbench 3’s flat frames and its icons of sixteen pens; and **Aqua**, early Mac OS X’s blue gel and deep gloss), and twenty-three colour schemes using Classic’s icons (Catppuccin, GitHub, One Dark Pro, Dracula, Tokyo Night, Solarized, Gruvbox, Nord, Rosé Pine, Kanagawa and&nbsp;more).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/olo-preferences-themes-dark.png">
    <img src="docs/img/olo-preferences-themes.png" width="830" alt="Preferences ▸ Themes: the looks and colour schemes in a list, the one chosen shown beside it with its icons, and Customize…">
  </picture>
  <br>
  <sub><b>Figure 5-1.</b> Preferences&nbsp;▸ Themes</sub>
</p>

Six icon sets come built in: Classic, Platinum, BeOS, AmigaOS, Aqua and **Flat** (front-facing icons with solid fills and no outlines, for any look). **Customize…** updates any theme’s colours, icons, or wallpaper live, and GTK, Qt, and Chrome follow immediately. Olo renders every window pixel-exact in light, dark, and night modes at 1×, 1.25×, 1.5×, 1.75×, and 2× without bitmap&nbsp;resampling.

### Light, Dark and Night; Displays and Sound

In **Preferences&nbsp;▸ Appearance**, choose Light, Dark or Automatic, which is dark between your night hours. **Night Mode** can be off, on or scheduled from one time to another, warming the screen to anywhere from 2500&nbsp;K to 6000&nbsp;K and shifting into it over a minute to three hours. Because Olo warms what goes to the display rather than tinting windows, screenshots keep their true colours, and each change fades over a second and a&nbsp;half.

| Setting | Choices |
| :-- | :-- |
| Theme | Light, Dark or Automatic (follows Night Mode’s schedule) |
| Night Mode | Off, On or Scheduled (From … To …) |
| Warmth | 2500&nbsp;K to 6000&nbsp;K |
| Shift gradually | 1&nbsp;minute to 3&nbsp;hours |
| Window title size | 10&nbsp;pt to 16&nbsp;pt |

Open **Preferences&nbsp;▸ Display** to arrange your screens on a map: drag one and it snaps edge to edge. Set each screen’s resolution, refresh rate, scale, HDR (with gain maps) and variable refresh on its own. With two GPUs, the one you aren’t using sleeps. A new resolution or refresh rate, or HDR turned on, goes back by itself after 15&nbsp;seconds unless you keep it, in case the screen goes dark. **Preferences&nbsp;▸ Sound** has outputs, microphones and volume in one&nbsp;window.

### Security, Login, Upgrades and Olo Rescue

Olo has its own login screen, Plymouth boot splash, start-up chime and screen saver. Lock the screen with <kbd>⌃⌘Q</kbd>, and unlock it with your password, your fingerprint (Touch ID) or your face (with an infrared camera); use FIDO security keys and Touch ID keyboards for `sudo` and Passwords; or turn on **Approve Without Asking** in Deskbar’s&nbsp;tray. On a handheld without a keyboard, you can choose **Never lock by itself** in **Preferences&nbsp;▸ Security&nbsp;▸ Screen Lock**. Anyone who picks up the unlocked computer can use it, even after it wakes. You can still choose **Lock Screen** in Deskbar.

Deskbar checks Olo’s releases and upgrades the running desktop in place. Your windows stay open, held by the session’s own Wayland proxy (were it off or unable to start, Olo’s apps would come back but other programs’ windows would close). Your terminals and Olo Agent Armada windows restore their state cleanly, Token Pool hands over as its own section says (new requests to the new version, those under way going on in the old for up to twenty minutes), and DiskBackup picks up where it stopped. When something goes wrong (a stuck driver, an incomplete backup, or a misconfigured setting), open **Olo Doctor** to see findings ranked by severity and apply available fixes with one&nbsp;click.

If a display change or a runaway process ever wedges your desktop, press <kbd>⌃⇧⌘⌫</kbd> (or <kbd>⌃⇧⌘Delete</kbd>) from anywhere, with the Control key itself (not Caps Lock), for **Olo Rescue**. It puts every window safely aside, sets every display to safe settings, and gives you a shell of its own, a process killer and every Preferences panel, without quitting a single app. Leave Rescue and your whole workspace comes back as it&nbsp;was.

<p align="right"><a href="#contents">↑ Contents</a></p>

## Measured

Olo apps skip drawing frames when nothing on screen has changed (the window server alone draws one invisible pixel per second while you use the desktop, for up to two minutes after, so the GPU keeps its memory ready for the next frame), and work that can take more than a frame runs on a worker thread with live progress and cancellation. Performance work is measured on release builds and recorded in the commit log against hardware budgets (8.3&nbsp;ms per frame at 120&nbsp;Hz, idle and active CPU, and input-to-pixel latency) rather than compared against other&nbsp;toolkits.

- **200 → 0** unchanged chart redraws per 10&nbsp;s: identical charts skip redrawing and cut CPU usage from 8.60% to&nbsp;0.90%.\
  <sub>[`6069d2d5f`](https://github.com/benmyles/olo/commit/6069d2d5f)&nbsp;· 21&nbsp;Nov&nbsp;2026</sub>
- **1.9% → 0.1%** idle Agent Screen CPU: wakeups fell from 90/s to 8/s, with 37&#8288;–&#8288;42&nbsp;ms from click to first new frame.\
  <sub>[`281482885`](https://github.com/benmyles/olo/commit/281482885)&nbsp;· 20&nbsp;Nov&nbsp;2026</sub>
- **4–10 → 0** idle Calendar frames per 10&nbsp;s: now 0.0% CPU and 0 wakeups in Month, Week, and Agenda views; stepping through months takes 0.71&nbsp;ms per frame (against an 8.3&nbsp;ms budget at 120&nbsp;Hz).\
  <sub>[`a5e17ca28`](https://github.com/benmyles/olo/commit/a5e17ca28)&nbsp;· 18&nbsp;Nov&nbsp;2026</sub>
- **244&nbsp;MiB → 44&nbsp;MiB** GPU memory for a full-screen 5K window after going unfocused (Tracker, headless, timeout shortened to 3&nbsp;s for measurement): drawing surfaces rebuild in 30.1&nbsp;ms on first return and 1.4&#8288;–&#8288;3.1&nbsp;ms after, with the next frame taking 1.8&#8288;–&#8288;3.6&nbsp;ms&nbsp;more.\
  <sub>[`965bdefd3`](https://github.com/benmyles/olo/commit/965bdefd3)&nbsp;· 17&nbsp;Nov&nbsp;2026</sub>
- **82.5–82.7% → 0.4–0.5%** CPU for the command palette watching 30,000 folders with one created or removed every 200&nbsp;ms: updates process only the affected entry (idle CPU across 36,873 folders dropped from&nbsp;3.9%).\
  <sub>[`7c02d4d12`](https://github.com/benmyles/olo/commit/7c02d4d12)&nbsp;· 14&nbsp;Nov&nbsp;2026</sub>

## Your Hardware

Olo is at its best on the computers it was developed on, where the display’s HDR and refresh rates, both GPUs, the touchpad’s palm rejection, the special keys, the fans, the battery’s charge limit and the speakers were each looked at, measured and made right. For any other computer there is a skill for coding agents that does the same for&nbsp;yours.

`olo-hardware` reads what your computer has, compares it with what Olo supports, agrees with you on what to do, then builds, tests, measures and documents it, the way the Lenovo ThinkPad P1 Gen&nbsp;9’s support was made. Running Olo, in a clone of this repository, start your coding agent and ask for&nbsp;it:

```text
git clone \
  https://github.com/benmyles/olo \
  && cd olo && claude \
    --model claude-opus-5-5 \
    --effort xhigh
```

In Claude Code, type `/olo-hardware`; in Codex, ask it to use the olo-hardware skill. Claude Opus 5.5 at extra-high effort, as that command starts it, is strongly recommended: the skill reads the whole of your computer and of Olo before it changes anything, then builds, tests and measures what it&nbsp;adds.

Olo puts its skills where Claude Code and Codex look for them as you log in. With another agent, or before you have logged in to Olo, tell&nbsp;it:<br>*read* `docs/skills/olo-hardware/SKILL.md` *and follow it*.

It changes nothing on your computer by itself: what needs your password becomes an Olo Doctor fix you apply with a button, and what it builds you install with Deskbar’s **Upgrade**. If the result would help others with the same computer, it offers to open a pull&nbsp;request.

## Building from Source and Hacking

To build Olo from source, on Fedora 44 or 45, Workstation or an atomic desktop such as Silverblue, or on Arch Linux or CachyOS, on `x86_64` or&nbsp;`aarch64`:

```text
git clone \
  https://github.com/benmyles/olo \
  && cd olo && tools/setup.sh
```

`tools/setup.sh` installs what is missing (compilers, libraries, Rust, Git LFS and drivers; with `pacman` on Arch), builds Olo into `~/.local/bin` and adds it to the login screen. On an atomic Fedora it builds Olo in a toolbox of its own (`olo-fedora-<release>`), which gets the compilers and dev tools; the computer itself has only what Olo runs with layered, and when it layers something it stops: restart into the new deployment and run it again. (`--no-toolbox` layers everything instead; `--toolbox` builds in a toolbox on Workstation too.) Run `tools/setup.sh` and `tools/install-session.sh` on the computer itself, not in the toolbox: they build there by themselves. When you pull and build again, Deskbar offers the new build in its tray, and its **Upgrade** installs it and reloads the running desktop in&nbsp;place.

To work on Olo itself, start with [docs/HACKING.md](docs/HACKING.md): the layout, the kit, the rules of look and feel, and testing in headless sessions (`tools/dev/tsession`). Beside it are [The Olo Book](docs/OLO-BOOK.md) (how the kits work and how to build with them), [docs/ICONS.md](docs/ICONS.md) (the icon and wallpaper guide), [docs/BRAND.md](docs/BRAND.md) (the brand), [docs/TODO.md](docs/TODO.md) (the work list) and [docs/journal](docs/journal) (a picture of every visible&nbsp;change).

The pictures here were taken on an Agent Screen of 3840&nbsp;×&nbsp;2160 pixels at 2×, in light and in dark, with a sample home folder and the apps’ own made-up&nbsp;data. `website/` is [olo&#8209;desktop.com](https://olo-desktop.com), a static site built by a small program of its own ([website/README.md](website/README.md)). For releases:

- `tools/release.sh` makes a release;
- `tools/publish-release.sh` builds, checks and publishes it from a Fedora 44 container;
- `tools/dev/installer-check` tries the Installer on a fresh Fedora in a virtual machine.

Olo was called Tabula until October 2026; installations from then upgrade in place, keeping&nbsp;everything.

## Wallpapers

Olo has its own abstract wallpapers in Olo blue and Olo yellow (**Orbit**, **Halo**, **Ribbons**, **Shapes**, **Glass** and **Dunes**, most with dark versions), beside the classic systems’ own, drawn again for 4K: Mac OS 9 and Mac OS X, AmigaOS, Windows 3.1 to 2000, OS/2 Warp and CDE, their patterns tiled as they were. Every 4K picture in the pack has an HDR gain map, and every theme comes with a wallpaper of the pack. **Preferences&nbsp;▸ Backgrounds** chooses one, or a colour, for each&nbsp;display.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/olo-backgrounds-dark.png">
    <img src="docs/img/olo-backgrounds.png" width="830" alt="Preferences ▸ Backgrounds: Olo’s own wallpapers in a grid, Orbit chosen, and the desktop colour">
  </picture>
  <br>
  <sub>Preferences&nbsp;▸ Backgrounds, on Olo’s own&nbsp;wallpapers</sub>
</p>

## The Brand

The Olo mark is a glossy ring in Olo blue and Olo yellow; the wordmark is set in Sora. [docs/BRAND.md](docs/BRAND.md) has the colours, the typeface, the logos and how they are made; the brand kit is on [olo&#8209;desktop.com](https://olo-desktop.com).

## Licence

Olo is under the MIT License ([LICENSE](LICENSE)). It includes third-party open-source components under their own licences: a renderer and style macros forked from Zed’s GPUI (Apache 2.0; GPUI itself is gone and won’t come back), Smithay (MIT), the Noto and Sora fonts (SIL Open Font License 1.1), Haiku’s cursors (MIT), and the Rust crates listed in its&nbsp;source.
