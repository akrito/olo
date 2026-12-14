#!/usr/bin/env python3
"""Maintain and verify the visual changelog at the top of README.md.

The visual changelog sits between HTML markers in README.md and holds up to
5 releases, newest first. The newest 2 releases stay expanded; releases 3 to 5
sit inside collapsible <details> blocks. Every image referenced by README.md
must exist as a regular Git blob (never Git LFS) and decode cleanly, and all
README prose must follow Olo's writing rules (no em/en dashes, no spaced --,
no hidden Unicode characters, no stock AI-slop phrasing).

Subcommands:
  add    Prepend (or idempotently replace) a release entry, enforce the
         5-release cap, collapse older entries, convert PNGs to WebP, and
         optionally prune orphaned changelog image folders.
  check  Validate README.md markers, release count, expand/collapse policy,
         every referenced image (existence, format magic, non-LFS), orphaned
         changelog folders, and humanizer prose rules.
"""

from __future__ import annotations

import argparse
import datetime
import html
import json
import os
import re
import shutil
import subprocess
import sys
import unicodedata
from dataclasses import dataclass
from pathlib import Path

START_MARKER = "<!-- visual-changelog:start -->"
END_MARKER = "<!-- visual-changelog:end -->"
RELEASE_START_RE = re.compile(
    r"^<!--\s*release:start\s+(\{.*?\})\s*-->$",
    re.MULTILINE,
)
RELEASE_END_RE_TEMPLATE = r"^<!--\s*release:end\s+{tag}\s*-->$"

DEFAULT_MAX_RELEASES = 5
DEFAULT_OPEN_COUNT = 2
DEFAULT_ASSET_DIR = "docs/readme/changelog"
DEFAULT_MAX_IMAGE_WIDTH = 1280
DEFAULT_WEBP_QUALITY = 90

LFS_POINTER_PREFIX = b"version https://git-lfs.github.com/spec/v1"

# Banned stock words and phrases from AGENTS.md and .claude/skills/humanizer/SKILL.md.
BANNED_SINGLE_WORDS = (
    "leverage",
    "leveraging",
    "leveraged",
    "utilize",
    "utilizing",
    "utilized",
    "facilitate",
    "facilitating",
    "facilitated",
    "empower",
    "empowering",
    "empowered",
    "streamline",
    "streamlining",
    "streamlined",
    "cutting-edge",
    "realm",
    "beacon",
    "multifaceted",
    "paramount",
    "transformative",
    "elevate",
    "elevating",
    "elevated",
    "embark",
    "embarking",
    "supercharge",
    "supercharging",
    "supercharged",
    "ever-evolving",
    "first-class",
    "unified",
    "seamless",
    "seamlessly",
    "delve",
    "delving",
    "tapestry",
    "groundbreaking",
    "synergy",
    "foster",
    "fostering",
    "showcase",
    "showcasing",
    "testament",
    "boasts",
    "nestled",
    "vibrant",
    "pivotal",
    "spearhead",
    "reimagine",
    "revolutionize",
)

BANNED_PHRASES = (
    "paradigm shift",
    "game changer",
    "game-changer",
    "this is huge",
    "this changes everything",
    "it's worth noting",
    "it is worth noting",
    "at the end of the day",
    "when it comes to",
    "in today's world",
    "what work in 2026 needs",
    "in order to",
    "going forward",
    "not just",
    "more than just",
)

BANNED_SINGLE_RE = re.compile(
    r"\b(?:" + "|".join(re.escape(w) for w in BANNED_SINGLE_WORDS) + r")\b",
    re.IGNORECASE,
)
BANNED_PHRASE_RE = re.compile(
    r"\b(?:" + "|".join(re.escape(p) for p in BANNED_PHRASES) + r")\b",
    re.IGNORECASE,
)
HARNESS_HYPE_RE = re.compile(
    r"\bharness(?:ing|ed)?\s+(?:the\s+)?(?:power|potential|capabilities|full)\b",
    re.IGNORECASE,
)
SPACED_DOUBLE_HYPHEN_RE = re.compile(r"(?:^|\s)--(?:\s|$)")
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
TAG_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")


@dataclass
class ReleaseEntry:
    tag: str
    date: str
    title: str
    body: str
    collapsed: bool = False


def default_repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def slugify(text: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    return slug[:48].strip("-") or "change"


def normalize_auto_prose(text: str) -> str:
    """Clean punctuation when pulling historical journal text automatically."""
    out = text.replace("\u2014", ": ").replace("\u2013", "-")
    out = re.sub(r"\s+--\s+", ": ", out)
    out = re.sub(r"\s+", " ", out).strip()
    return out


def strip_non_prose_preserving_lines(text: str) -> str:
    """Mask code blocks, inline code, HTML comments/tags, and URLs with spaces."""
    lines = text.splitlines(keepends=True)
    out_lines: list[str] = []
    in_fence = False
    fence_char = ""
    fence_len = 0

    for line in lines:
        stripped = line.lstrip(" \t")
        if not in_fence:
            m = re.match(r"^(`{3,}|~{3,})", stripped)
            if m:
                in_fence = True
                fence_char = m.group(1)[0]
                fence_len = len(m.group(1))
                out_lines.append("\n" if line.endswith("\n") else "")
                continue
            out_lines.append(line)
        else:
            if re.match(rf"^{re.escape(fence_char)}{{{fence_len},}}\s*$", stripped):
                in_fence = False
            out_lines.append("\n" if line.endswith("\n") else "")

    masked = "".join(out_lines)

    def blank_keep_newlines(match: re.Match[str]) -> str:
        return "".join("\n" if ch == "\n" else " " for ch in match.group(0))

    # Strip HTML comments, HTML tags, Markdown inline code, Markdown link targets,
    # and bare URLs while preserving line numbers.
    masked = re.sub(r"<!--.*?-->", blank_keep_newlines, masked, flags=re.DOTALL)
    masked = re.sub(r"<[^>]+>", blank_keep_newlines, masked, flags=re.DOTALL)
    masked = re.sub(r"`[^`\n]+`", blank_keep_newlines, masked)
    masked = re.sub(r"\]\([^)\n]+\)", lambda m: "]" + blank_keep_newlines(m)[1:], masked)
    masked = re.sub(r"https?://\S+", blank_keep_newlines, masked)
    return masked


def check_humanizer_prose(text: str, label: str = "README.md") -> list[str]:
    """Check Markdown prose against Olo's writing rules. Returns error lines."""
    errors: list[str] = []
    prose = strip_non_prose_preserving_lines(text)

    for lineno, line in enumerate(prose.splitlines(), start=1):
        # Hidden format, surrogate, or unexpected control characters.
        for ch in line:
            code = ord(ch)
            cat = unicodedata.category(ch)
            if ch in ("\t", "\r", "\n"):
                continue
            if cat in ("Cf", "Cc", "Cs") or code in (0x00A0, 0x2028, 0x2029):
                errors.append(
                    f"{label}:{lineno}: hidden or control character U+{code:04X}"
                )
                break

        if "\u2014" in line:
            errors.append(f"{label}:{lineno}: em dash (U+2014) is not allowed in Olo prose")
        if "\u2013" in line:
            errors.append(f"{label}:{lineno}: en dash (U+2013) is not allowed in Olo prose")

        # Skip pure Markdown rules/table separator lines when checking spaced `--`.
        compact = line.strip()
        is_md_rule = bool(re.match(r"^[-|:\s]+$", compact))
        if not is_md_rule and SPACED_DOUBLE_HYPHEN_RE.search(line):
            errors.append(f"{label}:{lineno}: spaced double hyphen (--) is not allowed in Olo prose")

        m_word = BANNED_SINGLE_RE.search(line)
        if m_word:
            errors.append(
                f"{label}:{lineno}: banned stock word {m_word.group(0)!r} in prose"
            )
        m_phrase = BANNED_PHRASE_RE.search(line)
        if m_phrase:
            errors.append(
                f"{label}:{lineno}: banned phrase {m_phrase.group(0)!r} in prose"
            )
        m_hype = HARNESS_HYPE_RE.search(line)
        if m_hype:
            errors.append(
                f"{label}:{lineno}: banned hype phrasing {m_hype.group(0)!r} in prose"
            )

    return errors


def split_readme_changelog(text: str) -> tuple[str, str, str]:
    """Split README into (prefix_with_start, inner_block, suffix_with_end)."""
    start_count = text.count(START_MARKER)
    end_count = text.count(END_MARKER)
    if start_count != 1 or end_count != 1:
        raise ValueError(
            f"expected exactly one {START_MARKER} and one {END_MARKER} "
            f"(found {start_count} start, {end_count} end)"
        )
    start_idx = text.index(START_MARKER)
    end_idx = text.index(END_MARKER)
    if end_idx < start_idx:
        raise ValueError(f"{END_MARKER} appears before {START_MARKER}")
    prefix = text[: start_idx + len(START_MARKER)]
    inner = text[start_idx + len(START_MARKER) : end_idx]
    suffix = text[end_idx:]
    return prefix, inner, suffix


def unwrap_entry_body(raw_inner: str, tag: str, date: str) -> tuple[str, bool]:
    """Extract normalized body content and whether the block was collapsed."""
    text = raw_inner.strip()
    if text.startswith("<details>") and text.endswith("</details>"):
        inner = text[len("<details>") : -len("</details>")].strip()
        summary_m = re.match(r"^<summary>.*?</summary>\s*", inner, flags=re.DOTALL)
        if not summary_m:
            raise ValueError(f"release {tag}: <details> block missing <summary>")
        body = inner[summary_m.end() :].strip()
        if body.startswith("<br>"):
            body = body[len("<br>") :].strip()
        return body, True

    heading_re = re.compile(
        rf"^###\s+`{re.escape(tag)}`\s*\({re.escape(date)}\)\s*\n+",
    )
    m = heading_re.match(text)
    if m:
        return text[m.end() :].strip(), False

    # Fallback: strip any first ### line mentioning the tag.
    lines = text.splitlines()
    if lines and lines[0].startswith("### ") and tag in lines[0]:
        return "\n".join(lines[1:]).strip(), False
    return text, False


def parse_changelog_entries(inner: str) -> list[ReleaseEntry]:
    """Parse all release blocks between the visual-changelog markers."""
    entries: list[ReleaseEntry] = []
    pos = 0
    for match in RELEASE_START_RE.finditer(inner):
        if match.start() < pos:
            continue
        gap = inner[pos : match.start()].strip()
        if gap:
            raise ValueError(
                f"unexpected content outside release markers: {gap[:80]!r}"
            )
        try:
            meta = json.loads(match.group(1))
        except ValueError as exc:
            raise ValueError(f"invalid release marker JSON: {exc}") from exc

        if not isinstance(meta, dict):
            raise ValueError("release marker metadata must be a JSON object")
        tag = meta.get("tag")
        date = meta.get("date")
        title = meta.get("title")
        if not isinstance(tag, str) or not TAG_RE.match(tag):
            raise ValueError(f"invalid release tag in marker: {tag!r}")
        if not isinstance(date, str) or not DATE_RE.match(date):
            raise ValueError(f"release {tag}: invalid date {date!r} (expected YYYY-MM-DD)")
        if not isinstance(title, str) or not title.strip():
            raise ValueError(f"release {tag}: missing non-empty title in marker")

        end_re = re.compile(
            RELEASE_END_RE_TEMPLATE.format(tag=re.escape(tag)),
            re.MULTILINE,
        )
        end_m = end_re.search(inner, match.end())
        if not end_m:
            raise ValueError(f"release {tag}: missing closing <!-- release:end {tag} -->")

        raw_body = inner[match.end() : end_m.start()]
        body, collapsed = unwrap_entry_body(raw_body, tag, date)
        entries.append(
            ReleaseEntry(
                tag=tag,
                date=date,
                title=title.strip(),
                body=body,
                collapsed=collapsed,
            )
        )
        pos = end_m.end()

    trailing = inner[pos:].strip()
    if trailing:
        raise ValueError(
            f"unexpected trailing content outside release markers: {trailing[:80]!r}"
        )
    return entries


def render_release_entry(entry: ReleaseEntry, collapsed: bool) -> str:
    meta_json = json.dumps(
        {"tag": entry.tag, "date": entry.date, "title": entry.title},
        ensure_ascii=False,
    ).replace("-->", "--\\u003e")
    start = f"<!-- release:start {meta_json} -->"
    end = f"<!-- release:end {entry.tag} -->"

    if collapsed:
        safe_title = html.escape(entry.title, quote=False)
        safe_tag = html.escape(entry.tag, quote=False)
        safe_date = html.escape(entry.date, quote=False)
        return (
            f"{start}\n"
            f"<details>\n"
            f"<summary><strong><code>{safe_tag}</code></strong> ({safe_date}): {safe_title}</summary>\n\n"
            f"<br>\n\n"
            f"{entry.body}\n\n"
            f"</details>\n"
            f"{end}"
        )

    return (
        f"{start}\n"
        f"### `{entry.tag}` ({entry.date})\n\n"
        f"{entry.body}\n"
        f"{end}"
    )


def render_changelog_section(
    entries: list[ReleaseEntry],
    open_count: int = DEFAULT_OPEN_COUNT,
) -> str:
    blocks = [
        render_release_entry(entry, collapsed=(idx >= open_count))
        for idx, entry in enumerate(entries)
    ]
    return "\n" + "\n\n".join(blocks) + "\n"


def format_caption_html(label: str | None, detail: str) -> tuple[str, str]:
    """Return (alt_text, inner_sub_html)."""
    if label:
        alt = label.strip()
        sub = f"<b>{html.escape(alt, quote=False)}</b>: {html.escape(detail.strip(), quote=False)}"
        return alt, sub

    # Support "Label: detail" shorthand in a single caption string.
    text = detail.strip()
    if ": " in text:
        head, tail = text.split(": ", 1)
        if 2 <= len(head) <= 50 and "." not in head:
            alt = head.strip()
            sub = f"<b>{html.escape(alt, quote=False)}</b>: {html.escape(tail.strip(), quote=False)}"
            return alt, sub
    alt = text[:90].rstrip(".")
    return alt, html.escape(text, quote=False)


def render_items_table(items: list[tuple[str, str | None, str]]) -> str:
    """Render visual changelog items as a balanced GitHub-compatible HTML table."""
    if not items:
        return ""

    if len(items) == 1:
        img_rel, label, detail = items[0]
        alt, sub = format_caption_html(label, detail)
        return (
            "<table>\n"
            "<tr>\n"
            '<td align="center" valign="top">\n'
            f'<img src="{html.escape(img_rel, quote=True)}" width="720" alt="{html.escape(alt, quote=True)}"><br>\n'
            f"<sub>{sub}</sub>\n"
            "</td>\n"
            "</tr>\n"
            "</table>"
        )

    cols = 3 if len(items) == 3 else 2
    col_width = "33%" if cols == 3 else "50%"
    rows: list[str] = []
    for i in range(0, len(items), cols):
        chunk = items[i : i + cols]
        cells: list[str] = []
        for img_rel, label, detail in chunk:
            alt, sub = format_caption_html(label, detail)
            cells.append(
                f'<td width="{col_width}" align="center" valign="top">\n'
                f'<img src="{html.escape(img_rel, quote=True)}" alt="{html.escape(alt, quote=True)}"><br>\n'
                f"<sub>{sub}</sub>\n"
                "</td>"
            )
        while len(cells) < cols:
            cells.append(f'<td width="{col_width}"></td>')
        rows.append("<tr>\n" + "\n".join(cells) + "\n</tr>")
    return "<table>\n" + "\n".join(rows) + "\n</table>"


def extract_summary_from_notes(notes_path: Path) -> str:
    """Extract the opening 1 to 3 sentence summary before the first heading."""
    raw = notes_path.read_text(encoding="utf-8")
    lines: list[str] = []
    started = False
    for line in raw.splitlines():
        stripped = line.strip()
        if stripped.startswith("#"):
            if started:
                break
            # Skip an optional top-level "# Title" before the summary if present,
            # though Olo release notes start directly with the summary paragraph.
            if stripped.startswith("##"):
                break
            continue
        if not stripped:
            if started:
                break
            continue
        started = True
        lines.append(stripped)
    summary = re.sub(r"\s+", " ", " ".join(lines)).strip()
    if not summary:
        raise ValueError(f"{notes_path}: no opening summary paragraph found before first heading")
    return summary


def derive_short_title(summary: str) -> str:
    """Derive a concise one-line release highlight from a summary paragraph."""
    first_sentence = re.split(r"(?<=[.!?])\s+", summary.strip(), maxsplit=1)[0]
    first_sentence = first_sentence.rstrip(".!?").strip()
    if len(first_sentence) <= 78:
        return first_sentence
    cut = first_sentence[:75].rsplit(" ", 1)[0].rstrip(",;:")
    return cut


def is_lfs_pointer_file(path: Path) -> bool:
    try:
        with path.open("rb") as f:
            return f.read(len(LFS_POINTER_PREFIX)) == LFS_POINTER_PREFIX
    except OSError:
        return False


def convert_to_webp(
    src: Path,
    dst: Path,
    max_width: int = DEFAULT_MAX_IMAGE_WIDTH,
    quality: int = DEFAULT_WEBP_QUALITY,
) -> None:
    if is_lfs_pointer_file(src):
        raise RuntimeError(
            f"{src} is an unsmudged Git LFS pointer; run `git lfs pull` first"
        )
    try:
        from PIL import Image
    except ImportError as exc:
        raise RuntimeError(
            "Pillow (PIL) is required to convert images to WebP; pass a .webp file directly or install python3-pillow"
        ) from exc

    dst.parent.mkdir(parents=True, exist_ok=True)
    with Image.open(src) as im:
        if im.mode not in ("RGB", "RGBA"):
            im = im.convert("RGB")
        w, h = im.size
        if w > max_width:
            nh = round(h * (max_width / w))
            im = im.resize((max_width, nh), Image.Resampling.LANCZOS)
        im.save(dst, format="WEBP", quality=quality, method=6)


def collect_journal_items(
    repo_root: Path,
    rev_range: str,
    max_items: int,
) -> list[tuple[Path, str | None, str]]:
    """Collect newly added visual journal screenshots in rev_range."""
    if not rev_range:
        return []
    proc = subprocess.run(
        [
            "git",
            "-C",
            str(repo_root),
            "diff",
            "--name-only",
            "--diff-filter=A",
            rev_range,
            "--",
            "docs/journal",
        ],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"git diff --diff-filter=A {rev_range} failed: {proc.stderr.strip()}"
        )
    added_images = {
        line.strip().removeprefix("docs/journal/")
        for line in proc.stdout.splitlines()
        if line.strip().endswith((".png", ".webp"))
    }
    if not added_images:
        return []

    entries_path = repo_root / "docs/journal/entries.json"
    entries_by_img: dict[str, dict[str, str]] = {}
    if entries_path.is_file():
        data = json.loads(entries_path.read_text(encoding="utf-8"))
        for entry in data:
            img = entry.get("image")
            if isinstance(img, str):
                entries_by_img[img] = entry

    def is_before_shot(rel: str, title: str) -> bool:
        low = f"{rel} {title}".lower()
        return "before-the-" in low or "before the " in low or "-before-" in low or "before fix" in low

    candidates: list[tuple[str, Path, str, str]] = []
    for rel in sorted(added_images, reverse=True):
        meta = entries_by_img.get(rel, {})
        title = normalize_auto_prose(str(meta.get("title") or Path(rel).stem.replace("-", " ")))
        caption = normalize_auto_prose(str(meta.get("caption") or title))
        if is_before_shot(rel, title):
            continue
        full = repo_root / "docs/journal" / rel
        if not full.is_file():
            continue
        ts = str(meta.get("time") or "")
        candidates.append((ts, full, title, caption))

    candidates.sort(key=lambda row: row[0], reverse=True)
    picked: list[tuple[Path, str | None, str]] = []
    for _ts, full, title, caption in candidates[:max_items]:
        if is_lfs_pointer_file(full):
            rel_display = full.relative_to(repo_root).as_posix()
            raise RuntimeError(
                f"{rel_display} is an unsmudged Git LFS pointer; run `git lfs pull` first"
            )
        if caption.lower() == title.lower():
            picked.append((full, None, title))
        else:
            picked.append((full, title, caption))
    return picked


def extract_image_refs(text: str) -> list[str]:
    """Return all local image paths referenced in Markdown or HTML tags."""
    # Ignore fenced code blocks, HTML comments, and inline code.
    lines = text.splitlines(keepends=True)
    active: list[str] = []
    in_fence = False
    fence_char = ""
    fence_len = 0
    for line in lines:
        stripped = line.lstrip(" \t")
        if not in_fence:
            m = re.match(r"^(`{3,}|~{3,})", stripped)
            if m:
                in_fence = True
                fence_char = m.group(1)[0]
                fence_len = len(m.group(1))
                continue
            active.append(line)
        else:
            if re.match(rf"^{re.escape(fence_char)}{{{fence_len},}}\s*$", stripped):
                in_fence = False

    body = "".join(active)
    body = re.sub(r"<!--.*?-->", "", body, flags=re.DOTALL)
    body = re.sub(r"`[^`\n]+`", "", body)

    refs: list[str] = []

    # Markdown images: ![alt](path "optional title")
    for m in re.finditer(r"!\[[^\]]*\]\(([^)\s]+)(?:\s+[\"'][^\"']*[\"'])?\)", body):
        refs.append(m.group(1))

    # HTML <img ... src="...">
    for tag_m in re.finditer(r"<img\b[^>]*>", body, flags=re.IGNORECASE | re.DOTALL):
        src_m = re.search(r'\bsrc\s*=\s*["\']([^"\']+)["\']', tag_m.group(0), flags=re.IGNORECASE)
        if src_m:
            refs.append(src_m.group(1))

    # HTML <source ... srcset="...">
    for tag_m in re.finditer(r"<source\b[^>]*>", body, flags=re.IGNORECASE | re.DOTALL):
        srcset_m = re.search(
            r'\bsrcset\s*=\s*["\']([^"\']+)["\']',
            tag_m.group(0),
            flags=re.IGNORECASE,
        )
        if srcset_m:
            for part in srcset_m.group(1).split(","):
                token = part.strip().split()[0] if part.strip() else ""
                if token:
                    refs.append(token)

    seen: set[str] = set()
    local_refs: list[str] = []
    for ref in refs:
        clean = ref.split("?", 1)[0].split("#", 1)[0]
        if clean.startswith(("http://", "https://", "data:")):
            continue
        if clean not in seen:
            seen.add(clean)
            local_refs.append(clean)
    return local_refs


def validate_image_bytes(relpath: str, raw: bytes) -> str | None:
    """Validate raw image bytes are non-empty, not an LFS pointer, and match format magic."""
    if not raw:
        return f"image {relpath} is empty"
    if raw.startswith(LFS_POINTER_PREFIX):
        return f"image {relpath} is a Git LFS pointer, not a regular Git blob"

    ext = Path(relpath).suffix.lower()
    if ext == ".webp":
        if len(raw) < 12 or raw[:4] != b"RIFF" or raw[8:12] != b"WEBP":
            return f"image {relpath} does not have a valid WebP header"
    elif ext == ".png":
        if raw[:8] != b"\x89PNG\r\n\x1a\n":
            return f"image {relpath} does not have a valid PNG header"
    elif ext in (".jpg", ".jpeg"):
        if raw[:3] != b"\xff\xd8\xff":
            return f"image {relpath} does not have a valid JPEG header"
    elif ext == ".gif":
        if raw[:6] not in (b"GIF87a", b"GIF89a"):
            return f"image {relpath} does not have a valid GIF header"
    elif ext == ".svg":
        if b"<svg" not in raw[:2048].lower():
            return f"image {relpath} does not contain an <svg> root element"
    else:
        return f"image {relpath} has unsupported extension {ext!r}"
    return None


def git_check_lfs_attrs(
    repo_root: Path,
    relpaths: list[str],
    rev: str | None = None,
) -> dict[str, str]:
    """Return mapping of relpath -> git filter attribute (e.g. 'lfs' or 'unspecified')."""
    if not relpaths:
        return {}
    cmd = ["git", "-C", str(repo_root), "check-attr"]
    if rev:
        cmd.extend(["--source", rev])
    cmd.extend(["filter", "--", *relpaths])
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        return {}
    attrs: dict[str, str] = {}
    for line in proc.stdout.splitlines():
        parts = line.rsplit(": ", 2)
        if len(parts) == 3 and parts[1] == "filter":
            attrs[parts[0]] = parts[2].strip()
    return attrs


def is_git_repo(path: Path) -> bool:
    proc = subprocess.run(
        ["git", "-C", str(path), "rev-parse", "--git-dir"],
        capture_output=True,
        text=True,
    )
    return proc.returncode == 0


def parse_item_spec(spec: str) -> tuple[str, str | None, str]:
    """Parse IMG::CAPTION or IMG::LABEL::DETAIL."""
    parts = spec.split("::")
    if len(parts) == 2:
        img, caption = parts
        if not img.strip() or not caption.strip():
            raise ValueError(f"invalid --item {spec!r}: expected IMG::CAPTION or IMG::LABEL::DETAIL")
        return img.strip(), None, caption.strip()
    if len(parts) == 3:
        img, label, detail = parts
        if not img.strip() or not label.strip() or not detail.strip():
            raise ValueError(f"invalid --item {spec!r}: expected IMG::LABEL::DETAIL")
        return img.strip(), label.strip(), detail.strip()
    raise ValueError(f"invalid --item {spec!r}: expected IMG::CAPTION or IMG::LABEL::DETAIL")


def cmd_add(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root).resolve() if args.repo_root else default_repo_root()
    readme_path = Path(args.readme).resolve() if args.readme else (repo_root / "README.md")
    asset_dir_rel = args.asset_dir.strip("/")

    if not TAG_RE.match(args.tag):
        print(f"readme-changelog: invalid tag {args.tag!r}", file=sys.stderr)
        return 1
    if args.max < 1:
        print("readme-changelog: --max must be at least 1", file=sys.stderr)
        return 1
    if args.open_count < 0:
        print("readme-changelog: --open-count cannot be negative", file=sys.stderr)
        return 1

    date_str = args.date
    if not date_str:
        # Try git tag commit date if the tag exists, otherwise today UTC.
        if is_git_repo(repo_root):
            p = subprocess.run(
                ["git", "-C", str(repo_root), "log", "-1", "--format=%cs", args.tag],
                capture_output=True,
                text=True,
            )
            if p.returncode == 0 and DATE_RE.match(p.stdout.strip()):
                date_str = p.stdout.strip()
        if not date_str:
            date_str = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d")
    if not DATE_RE.match(date_str):
        print(f"readme-changelog: invalid date {date_str!r} (expected YYYY-MM-DD)", file=sys.stderr)
        return 1

    summary = args.summary.strip() if args.summary else ""
    if not summary and args.from_notes:
        try:
            summary = extract_summary_from_notes(Path(args.from_notes))
        except (OSError, ValueError) as exc:
            print(f"readme-changelog: {exc}", file=sys.stderr)
            return 1
    if not summary:
        print("readme-changelog: provide --summary or --from-notes", file=sys.stderr)
        return 1

    title = args.title.strip() if args.title else derive_short_title(summary)

    # Validate explicit prose fields before writing anything.
    prose_errors: list[str] = []
    prose_errors.extend(check_humanizer_prose(title, label="--title"))
    prose_errors.extend(check_humanizer_prose(summary, label="--summary"))

    raw_items: list[tuple[Path, str | None, str, str | None]] = []
    if args.item:
        for spec in args.item:
            try:
                img_spec, label, detail = parse_item_spec(spec)
            except ValueError as exc:
                print(f"readme-changelog: {exc}", file=sys.stderr)
                return 1
            if label:
                prose_errors.extend(check_humanizer_prose(label, label="--item label"))
            prose_errors.extend(check_humanizer_prose(detail, label="--item caption"))
            src_path = Path(img_spec)
            if not src_path.is_absolute():
                src_path = (repo_root / src_path).resolve()
            if not src_path.is_file():
                print(f"readme-changelog: item image not found: {img_spec}", file=sys.stderr)
                return 1
            raw_items.append((src_path, label, detail, img_spec))
    elif args.from_journal:
        try:
            journal_items = collect_journal_items(repo_root, args.from_journal, args.max_items)
        except RuntimeError as exc:
            print(f"readme-changelog: {exc}", file=sys.stderr)
            return 1
        for src_path, label, detail in journal_items:
            raw_items.append((src_path, label, detail, None))

    if prose_errors:
        for err in prose_errors:
            print(f"readme-changelog: {err}", file=sys.stderr)
        return 1

    readme_text = readme_path.read_text(encoding="utf-8")
    try:
        prefix, inner, suffix = split_readme_changelog(readme_text)
        entries = parse_changelog_entries(inner)
    except ValueError as exc:
        print(f"readme-changelog: {exc}", file=sys.stderr)
        return 1

    # Prepare images for this release.
    dry_assets_root = Path(args.dry_run_assets).resolve() if args.dry_run_assets else None
    assets_base = dry_assets_root if dry_assets_root else repo_root
    tag_asset_rel_dir = f"{asset_dir_rel}/{args.tag}"
    used_names: set[str] = set()
    rendered_items: list[tuple[str, str | None, str]] = []

    for idx, (src_path, label, detail, raw_spec) in enumerate(raw_items, start=1):
        if is_lfs_pointer_file(src_path):
            print(
                f"readme-changelog: {raw_spec or src_path} is an unsmudged Git LFS pointer; run `git lfs pull` first",
                file=sys.stderr,
            )
            return 1
        # Reuse in-place if already a WebP under docs/readme/changelog/<tag>/ (or --no-convert).
        reusable_rel: str | None = None
        try:
            rel_to_repo = src_path.relative_to(repo_root).as_posix()
            if rel_to_repo.startswith(f"{tag_asset_rel_dir}/") and (
                src_path.suffix.lower() == ".webp" or args.no_convert
            ):
                reusable_rel = rel_to_repo
        except ValueError:
            pass

        if reusable_rel:
            if dry_assets_root:
                dst = dry_assets_root / reusable_rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src_path, dst)
            rendered_items.append((reusable_rel, label, detail))
            continue

        if args.no_convert:
            try:
                rel_to_repo = src_path.relative_to(repo_root).as_posix()
            except ValueError:
                print(
                    f"readme-changelog: --no-convert requires image inside repo root: {raw_spec or src_path}",
                    file=sys.stderr,
                )
                return 1
            rendered_items.append((rel_to_repo, label, detail))
            continue

        stem = slugify(label or src_path.stem)
        candidate = f"{stem}.webp"
        n = 2
        while candidate in used_names:
            candidate = f"{stem}-{n}.webp"
            n += 1
        used_names.add(candidate)

        rel_dst = f"{tag_asset_rel_dir}/{candidate}"
        dst_path = assets_base / rel_dst
        if src_path.suffix.lower() == ".webp":
            dst_path.parent.mkdir(parents=True, exist_ok=True)
            if src_path.resolve() != dst_path.resolve():
                shutil.copy2(src_path, dst_path)
        else:
            try:
                convert_to_webp(
                    src_path,
                    dst_path,
                    max_width=args.max_width,
                    quality=args.quality,
                )
            except Exception as exc:
                print(f"readme-changelog: failed to convert {src_path}: {exc}", file=sys.stderr)
                return 1
        rendered_items.append((rel_dst, label, detail))

    table_html = render_items_table(rendered_items)
    body = f"{summary}\n\n{table_html}" if table_html else summary
    new_entry = ReleaseEntry(tag=args.tag, date=date_str, title=title, body=body)

    # Idempotent update if tag already exists; otherwise prepend and cap at --max.
    existing_idx = next((i for i, e in enumerate(entries) if e.tag == args.tag), None)
    dropped: list[ReleaseEntry] = []
    if existing_idx is not None:
        entries[existing_idx] = new_entry
    else:
        entries.insert(0, new_entry)
    if len(entries) > args.max:
        dropped = entries[args.max :]
        entries = entries[: args.max]

    new_inner = render_changelog_section(entries, open_count=args.open_count)
    updated_readme = prefix + new_inner + suffix

    # Write output.
    out_path = Path(args.dry_run_out).resolve() if args.dry_run_out else readme_path
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(updated_readme, encoding="utf-8")

    # Prune orphaned changelog directories and unreferenced files inside active
    # tag folders (only when writing in place, not dry-run).
    pruned: list[str] = []
    if args.prune_images and not args.dry_run_out:
        active_refs = set(extract_image_refs(updated_readme))
        changelog_root = repo_root / asset_dir_rel
        if changelog_root.is_dir():
            for child in sorted(changelog_root.iterdir()):
                if child.is_file():
                    rel = child.relative_to(repo_root).as_posix()
                    if rel not in active_refs:
                        child.unlink()
                        pruned.append(rel)
                    continue
                if not child.is_dir():
                    continue
                still_used = False
                removed_files: list[str] = []
                for f in sorted(child.rglob("*")):
                    if f.is_file():
                        rel = f.relative_to(repo_root).as_posix()
                        if rel in active_refs:
                            still_used = True
                        else:
                            f.unlink()
                            removed_files.append(rel)
                if not still_used:
                    shutil.rmtree(child, ignore_errors=True)
                    pruned.append(child.relative_to(repo_root).as_posix())
                else:
                    pruned.extend(removed_files)

    action = "replaced" if existing_idx is not None else "added"
    dropped_msg = f", dropped {', '.join(e.tag for e in dropped)}" if dropped else ""
    pruned_msg = f", pruned {', '.join(pruned)}" if pruned else ""
    print(
        f"readme-changelog: {action} {args.tag} ({len(rendered_items)} image(s); "
        f"{len(entries)}/{args.max} releases kept{dropped_msg}{pruned_msg})"
    )
    return 0


def cmd_check(args: argparse.Namespace) -> int:
    repo_root = Path(args.repo_root).resolve() if args.repo_root else default_repo_root()
    extra_root = Path(args.extra_root).resolve() if args.extra_root else None
    asset_dir_rel = args.asset_dir.strip("/")
    rev = args.rev

    errors: list[str] = []

    if rev:
        shown = subprocess.run(
            ["git", "-C", str(repo_root), "show", f"{rev}:README.md"],
            capture_output=True,
        )
        if shown.returncode != 0:
            print(f"readme-changelog: cannot read README.md at {rev}", file=sys.stderr)
            return 1
        try:
            readme_text = shown.stdout.decode("utf-8")
        except UnicodeDecodeError as exc:
            print(f"readme-changelog: README.md at {rev} is not valid UTF-8: {exc}", file=sys.stderr)
            return 1
        readme_label = f"{rev}:README.md"
    else:
        readme_path = Path(args.readme).resolve() if args.readme else (repo_root / "README.md")
        if not readme_path.is_file():
            print(f"readme-changelog: file not found: {readme_path}", file=sys.stderr)
            return 1
        try:
            readme_text = readme_path.read_text(encoding="utf-8")
        except UnicodeDecodeError as exc:
            print(f"readme-changelog: {readme_path} is not valid UTF-8: {exc}", file=sys.stderr)
            return 1
        readme_label = str(readme_path.name)

    # 1. Markers and release entries.
    entries: list[ReleaseEntry] = []
    try:
        _prefix, inner, _suffix = split_readme_changelog(readme_text)
        entries = parse_changelog_entries(inner)
    except ValueError as exc:
        errors.append(str(exc))

    if entries:
        if len(entries) > args.max:
            errors.append(
                f"visual changelog has {len(entries)} releases (maximum is {args.max})"
            )
        seen_tags: set[str] = set()
        for idx, entry in enumerate(entries):
            if entry.tag in seen_tags:
                errors.append(f"duplicate release tag {entry.tag!r} in visual changelog")
            seen_tags.add(entry.tag)
            want_collapsed = idx >= args.open_count
            if entry.collapsed != want_collapsed:
                expected = "collapsed in <details>" if want_collapsed else "expanded"
                errors.append(
                    f"release {entry.tag} at position {idx + 1} should be {expected}"
                )
        if args.require_tag and entries[0].tag != args.require_tag:
            errors.append(
                f"newest visual changelog release is {entries[0].tag}, expected {args.require_tag}"
            )
    elif not errors:
        errors.append("visual changelog contains zero releases")

    # 2. Verify every local image referenced anywhere in README.md.
    image_refs = extract_image_refs(readme_text)
    check_lfs_paths: list[str] = []
    for ref in image_refs:
        if ref.startswith("/") or ".." in Path(ref).parts:
            errors.append(f"image path {ref!r} must be relative and stay inside the repository")
            continue

        raw_bytes: bytes | None = None
        in_extra_only = False
        if rev:
            cat = subprocess.run(
                ["git", "-C", str(repo_root), "cat-file", "-p", f"{rev}:{ref}"],
                capture_output=True,
            )
            if cat.returncode != 0:
                errors.append(f"referenced image missing at {rev}: {ref}")
                continue
            raw_bytes = cat.stdout
        else:
            candidate = None
            if extra_root and (extra_root / ref).is_file():
                candidate = extra_root / ref
                in_extra_only = not (repo_root / ref).is_file()
            elif (repo_root / ref).is_file():
                candidate = repo_root / ref
            if candidate is None:
                errors.append(f"referenced image does not exist: {ref}")
                continue
            raw_bytes = candidate.read_bytes()

        img_err = validate_image_bytes(ref, raw_bytes)
        if img_err:
            errors.append(img_err)
        if not in_extra_only or is_git_repo(repo_root):
            check_lfs_paths.append(ref)

    if not args.skip_git_lfs and check_lfs_paths and is_git_repo(repo_root):
        attrs = git_check_lfs_attrs(repo_root, check_lfs_paths, rev=rev)
        for ref, flt in sorted(attrs.items()):
            if flt == "lfs":
                errors.append(
                    f"image {ref} is tracked by Git LFS (.gitattributes filter=lfs); "
                    "use a non-LFS WebP under docs/readme/ or website/assets/img/"
                )

    # 3. Check for orphaned tag directories and unreferenced files under docs/readme/changelog/.
    # Skip when --extra-root is used for a non-destructive --dry-run preview.
    active_tags = {e.tag for e in entries}
    active_ref_set = set(image_refs)
    if rev:
        listed = subprocess.run(
            [
                "git",
                "-C",
                str(repo_root),
                "ls-tree",
                "-r",
                "--name-only",
                rev,
                "--",
                asset_dir_rel,
            ],
            capture_output=True,
            text=True,
        )
        if listed.returncode == 0:
            orphan_dirs: set[str] = set()
            orphan_files: list[str] = []
            for line in listed.stdout.splitlines():
                rel = line.strip()
                if not rel or rel in active_ref_set:
                    continue
                sub = rel.removeprefix(f"{asset_dir_rel}/")
                parts = sub.split("/", 1)
                if len(parts) == 2 and parts[0] not in active_tags:
                    orphan_dirs.add(f"{asset_dir_rel}/{parts[0]}")
                else:
                    orphan_files.append(rel)
            for orphan in sorted(orphan_dirs):
                errors.append(
                    f"stale changelog image directory {orphan} is not in the last {args.max} releases"
                )
            for orphan_file in sorted(orphan_files):
                errors.append(
                    f"unreferenced changelog image {orphan_file} is not referenced in README.md"
                )
    elif not extra_root:
        changelog_root = repo_root / asset_dir_rel
        if changelog_root.is_dir():
            orphan_dirs_disk: set[str] = set()
            orphan_files_disk: list[str] = []
            for f in sorted(changelog_root.rglob("*")):
                if not f.is_file():
                    continue
                rel = f.relative_to(repo_root).as_posix()
                if rel in active_ref_set:
                    continue
                sub = rel.removeprefix(f"{asset_dir_rel}/")
                parts = sub.split("/", 1)
                if len(parts) == 2 and parts[0] not in active_tags:
                    orphan_dirs_disk.add(f"{asset_dir_rel}/{parts[0]}")
                else:
                    orphan_files_disk.append(rel)
            for orphan in sorted(orphan_dirs_disk):
                errors.append(
                    f"stale changelog image directory {orphan} is not in the last {args.max} releases"
                )
            for orphan_file in sorted(orphan_files_disk):
                errors.append(
                    f"unreferenced changelog image {orphan_file} is not referenced in README.md"
                )

    # 4. Humanizer prose rules (including release marker titles before they collapse).
    errors.extend(check_humanizer_prose(readme_text, label=readme_label))
    for entry in entries:
        errors.extend(
            check_humanizer_prose(entry.title, label=f"{readme_label} ({entry.tag} title)")
        )

    if errors:
        for err in errors:
            print(f"readme-changelog: {err}", file=sys.stderr)
        return 1

    tags_summary = ", ".join(e.tag for e in entries)
    print(
        f"readme-changelog: ok ({len(entries)}/{args.max} releases: {tags_summary}; "
        f"{len(image_refs)} non-LFS images verified; prose clean)"
    )
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Maintain and validate the visual changelog in README.md.",
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_add = sub.add_parser("add", help="Prepend or replace a release in README.md.")
    p_add.add_argument("--tag", required=True, help="Release tag, e.g. v2026.12.15")
    p_add.add_argument("--date", help="Release date YYYY-MM-DD (defaults to tag date or today UTC)")
    p_add.add_argument("--title", help="Short one-line highlight for collapsed <summary>")
    p_add.add_argument("--summary", help="Concise 1 to 2 sentence summary paragraph")
    p_add.add_argument("--from-notes", help="Read summary paragraph from a release notes file")
    p_add.add_argument(
        "--item",
        action="append",
        help="Screenshot item as IMG::CAPTION or IMG::LABEL::DETAIL (repeatable)",
    )
    p_add.add_argument(
        "--from-journal",
        help="Auto-select screenshots added to docs/journal/ in git range PREV..SHA",
    )
    p_add.add_argument("--max-items", type=int, default=4, help="Max journal screenshots to pick (default 4)")
    p_add.add_argument("--max", type=int, default=DEFAULT_MAX_RELEASES, help="Max releases kept (default 5)")
    p_add.add_argument(
        "--open-count",
        type=int,
        default=DEFAULT_OPEN_COUNT,
        help="Newest releases left expanded (default 2)",
    )
    p_add.add_argument("--readme", help="Path to README.md (default: <repo>/README.md)")
    p_add.add_argument("--repo-root", help="Repository root directory")
    p_add.add_argument("--asset-dir", default=DEFAULT_ASSET_DIR, help="Relative directory for changelog WebPs")
    p_add.add_argument("--max-width", type=int, default=DEFAULT_MAX_IMAGE_WIDTH)
    p_add.add_argument("--quality", type=int, default=DEFAULT_WEBP_QUALITY)
    p_add.add_argument("--no-convert", action="store_true", help="Do not convert images to WebP")
    p_add.add_argument("--prune-images", action="store_true", help="Remove dropped releases' unused image folders")
    p_add.add_argument("--dry-run-out", help="Write updated README to this path instead of editing in place")
    p_add.add_argument("--dry-run-assets", help="Write converted assets under this root instead of repo root")
    p_add.set_defaults(func=cmd_add)

    p_check = sub.add_parser("check", help="Validate README.md visual changelog, images, and prose.")
    p_check.add_argument("--readme", help="Path to README.md (default: <repo>/README.md)")
    p_check.add_argument("--repo-root", help="Repository root directory")
    p_check.add_argument("--extra-root", help="Additional root directory for dry-run generated images")
    p_check.add_argument("--rev", help="Validate README.md and images at this git revision")
    p_check.add_argument("--max", type=int, default=DEFAULT_MAX_RELEASES, help="Max releases allowed (default 5)")
    p_check.add_argument(
        "--open-count",
        type=int,
        default=DEFAULT_OPEN_COUNT,
        help="Newest releases expected expanded (default 2)",
    )
    p_check.add_argument("--require-tag", help="Require this tag to be the newest release")
    p_check.add_argument("--asset-dir", default=DEFAULT_ASSET_DIR, help="Relative directory for changelog WebPs")
    p_check.add_argument("--skip-git-lfs", action="store_true", help="Skip git check-attr filter=lfs check")
    p_check.set_defaults(func=cmd_check)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
