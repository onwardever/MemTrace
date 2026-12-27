#!/usr/bin/env python3
"""Validate Markdown links/anchors and README Standard Readme structure (stdlib only).

Default target set (run from repository root or any cwd):
  - README.md, CONTRIBUTING.md
  - docs/**/*.md (recursive)
  - deploy/*/README.md
  - spec/examples/README.md

Checks performed:
  1. Fenced code blocks are balanced (CommonMark backtick/tilde fence lengths).
  2. Inline Markdown links outside code fences/spans: no backslashes in targets, relative file/dir targets
     exist on disk, `#fragment` anchors on .md files match GitHub-style heading slugs, targets do not escape
     the repository root. Reference link definitions `[label]: target` have valid targets as well.
  3. README Standard Readme rules (Chinese translated headings mapped in CONTRIBUTING.md):
     - Title `# MemTrace` on first non-empty line
     - Badges without their own heading, newline-delimited badge lines after title
     - Short description: no heading, no `> ` prefix, single paragraph line, < 120 characters
     - Long description without its own heading before `## 目录`
     - `## 目录` ToC links all level-2 `##` sections (in order, excluding `## 目录` itself)
     - `## 安装` and `## 使用` present with fenced code examples
     - `## 参与贡献` links to `CONTRIBUTING.md` and GitHub Issues
     - Last `##` section is `## 许可` containing `Apache-2.0` and a link to `LICENSE`

Usage:
  python3 scripts/validate_docs.py                # validate default set
  python3 scripts/validate_docs.py FILE [FILE...] # validate specific files (links/anchors only)
"""
from __future__ import annotations

import os
import re
import sys
import urllib.parse
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

FENCE_RE = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
ATX_HEADING_RE = re.compile(r"^ {0,3}(#{1,6})\s+(.+?)\s*#*\s*$")
LINK_RE = re.compile(r"!?\[[^\]\n]*\]\(\s*(<[^>\n]+>|[^)\s]+)(?:\s+(?:\"[^\"\n]*\"|'[^'\n]*'))?\s*\)")
REF_DEF_RE = re.compile(r"^ {0,3}\[([^\]]+)\]:\s+(\S+)")


def gh_slug_base(title: str) -> str:
    """Approximate github-slugger base slug (matches github-slugger JS range rules for our headings)."""
    s = title.strip().lower()
    out = []
    for ch in s:
        o = ord(ch)
        if ch in (" ", "-", "_") or ("0" <= ch <= "9") or ("a" <= ch <= "z") or (0x00C0 <= o <= 0xFFFF):
            out.append(ch)
    return "".join(out).replace(" ", "-")


def parse_markdown(path: Path) -> tuple[list[str], dict[int, str], set[str]]:
    """Return (cleaned_lines with code replaced by empty strings to preserve line numbers,
    map line_idx_1based -> heading slug for all ATX headings, map heading_slug -> list of heading levels)."""
    raw = path.read_text(encoding="utf-8").splitlines()
    clean: list[str] = []
    fence_char: str | None = None
    fence_len = 0
    fence_start_line = 0
    headings: list[tuple[int, str, int]] = []

    for idx, line in enumerate(raw, start=1):
        fm = FENCE_RE.match(line)
        if fence_char is None:
            if fm:
                fence_char = fm.group(1)[0]
                fence_len = len(fm.group(1))
                fence_start_line = idx
                clean.append("")
                continue
            clean.append(line)
            hm = ATX_HEADING_RE.match(line)
            if hm:
                level = len(hm.group(1))
                title = hm.group(2).strip()
                title_no_md = re.sub(r"`([^`]*)`", r"\1", title)
                headings.append((idx, title_no_md, level))
        else:
            if fm and fm.group(1)[0] == fence_char and len(fm.group(1)) >= fence_len and fm.group(2).strip() == "":
                fence_char = None
                fence_len = 0
            clean.append("")

    slug_lines: dict[int, str] = {}
    counts: dict[str, int] = {}
    for line_no, title, _level in headings:
        base = gh_slug_base(title)
        n = counts.get(base, 0)
        counts[base] = n + 1
        slug = base if n == 0 else f"{base}-{n}"
        slug_lines[line_no] = slug

    # Return raw headings encoded in slug_lines via line number; callers can also re-read raw lines if needed.
    return clean, slug_lines, {t for _, t, _ in headings}


def heading_slugs_of(path: Path) -> set[str]:
    raw = path.read_text(encoding="utf-8").splitlines()
    fence_char = None
    fence_len = 0
    titles: list[str] = []
    for line in raw:
        fm = FENCE_RE.match(line)
        if fence_char is None:
            if fm:
                fence_char = fm.group(1)[0]
                fence_len = len(fm.group(1))
                continue
            hm = ATX_HEADING_RE.match(line)
            if hm:
                title = re.sub(r"`([^`]*)`", r"\1", hm.group(2).strip())
                titles.append(title)
        else:
            if fm and fm.group(1)[0] == fence_char and len(fm.group(1)) >= fence_len and fm.group(2).strip() == "":
                fence_char = None
                fence_len = 0
    slugs: set[str] = set()
    counts: dict[str, int] = {}
    for t in titles:
        b = gh_slug_base(t)
        n = counts.get(b, 0)
        counts[b] = n + 1
        slugs.add(b if n == 0 else f"{b}-{n}")
    return slugs


def validate_links_and_fences(path: Path, errors: list[str]) -> int:
    rel_display = path.relative_to(REPO_ROOT).as_posix() if path.is_relative_to(REPO_ROOT) else str(path)
    raw = path.read_text(encoding="utf-8").splitlines()
    clean: list[str] = []
    fence_char = None
    fence_len = 0
    fence_start = 0
    has_fence = False

    for idx, line in enumerate(raw, start=1):
        fm = FENCE_RE.match(line)
        if fence_char is None:
            if fm:
                fence_char = fm.group(1)[0]
                fence_len = len(fm.group(1))
                fence_start = idx
                has_fence = True
                clean.append("")
                continue
            clean.append(re.sub(r"`+[^`]*`+", "", line))
        else:
            if fm and fm.group(1)[0] == fence_char and len(fm.group(1)) >= fence_len and fm.group(2).strip() == "":
                fence_char = None
                fence_len = 0
            clean.append("")

    if fence_char is not None:
        errors.append(f"{rel_display}:{fence_start}: unclosed fenced code block ({fence_char * fence_len})")

    text = "\n".join(clean)
    links_checked = 0

    targets: list[tuple[int, str]] = []
    for m in LINK_RE.finditer(text):
        ln_no = text.count("\n", 0, m.start()) + 1
        url = m.group(1)
        if url.startswith("<") and url.endswith(">"):
            url = url[1:-1]
        targets.append((ln_no, url))
    for m in REF_DEF_RE.finditer(text):
        ln_no = text.count("\n", 0, m.start()) + 1
        targets.append((ln_no, m.group(2)))

    for ln_no, url in targets:
        if not url or url.startswith(("http://", "https://", "mailto:", "tel:", "data:")):
            continue
        if "\\" in url:
            errors.append(f"{rel_display}:{ln_no}: link target uses backslash path separator: {url!r}")
            continue
        url_dec = urllib.parse.unquote(url)
        path_part, sep, frag = url_dec.partition("#")
        # strip optional query string before fragment
        path_part = path_part.split("?", 1)[0]
        base_dir = path.parent
        target_path = (base_dir / path_part).resolve() if path_part else path.resolve()
        links_checked += 1

        root_resolved = REPO_ROOT.resolve()
        try:
            target_path.relative_to(root_resolved)
        except ValueError:
            errors.append(f"{rel_display}:{ln_no}: link escapes repository root: {url!r}")
            continue

        if not target_path.exists():
            errors.append(f"{rel_display}:{ln_no}: broken local link target (not found): {url!r} -> {target_path}")
            continue

        if sep and frag and target_path.is_file() and target_path.suffix.lower() in (".md", ".markdown"):
            slugs = heading_slugs_of(target_path)
            frag_cmp = frag.strip()
            if frag_cmp not in slugs:
                errors.append(
                    f"{rel_display}:{ln_no}: broken heading anchor {frag_cmp!r} in {target_path.relative_to(root_resolved).as_posix()}"
                )
    return links_checked


def section_span(lines: list[str], heading_line_idx: int, h2_positions: list[int]) -> tuple[int, int]:
    start = heading_line_idx + 1
    later = [p for p in h2_positions if p > heading_line_idx]
    end = later[0] if later else len(lines)
    return start, end


def validate_readme(path: Path, errors: list[str]) -> None:
    raw = path.read_text(encoding="utf-8").splitlines()
    clean, _slug_map, _ = parse_markdown(path)
    non_empty = [ln for ln in clean if ln.strip()]

    if not non_empty or non_empty[0].strip() != "# MemTrace":
        errors.append("README.md: first heading must be `# MemTrace`")
        return

    # Locate H2 headings with exact line indices and slugs in document order
    h2_items: list[tuple[int, str, str]] = []
    counts: dict[str, int] = {}
    for idx, line in enumerate(clean):
        hm = ATX_HEADING_RE.match(line)
        if hm and len(hm.group(1)) == 2:
            title = re.sub(r"`([^`]*)`", r"\1", hm.group(2).strip())
            b = gh_slug_base(title)
            n = counts.get(b, 0)
            counts[b] = n + 1
            slug = b if n == 0 else f"{b}-{n}"
            h2_items.append((idx, title, slug))
    h2_pos = [i for i, _, _ in h2_items]
    h2_titles = [t for _, t, _ in h2_items]

    # Badges and Short Description / Long Description before first H2
    first_h2_idx = h2_pos[0] if h2_pos else len(clean)
    pre_lines = [(i, clean[i].strip()) for i in range(first_h2_idx) if clean[i].strip()]
    # pre_lines[0] is '# MemTrace'
    pos = 1
    badge_count = 0
    badge_re = re.compile(r"^\[!\[.*\]\(.*\)\]\(.*\)$")
    while pos < len(pre_lines) and badge_re.match(pre_lines[pos][1]):
        badge_count += 1
        pos += 1
    if badge_count == 0:
        errors.append("README.md: expected at least one newline-delimited badge line after `# MemTrace` with no heading")
    for i in range(first_h2_idx):
        ln = clean[i].strip()
        if ATX_HEADING_RE.match(ln) and not ln.startswith("# MemTrace"):
            errors.append(f"README.md:{i + 1}: no heading allowed among badges/short/long description before `## 目录`")

    if pos >= len(pre_lines):
        errors.append("README.md: missing short description paragraph after badges")
        return
    short_idx, short_line = pre_lines[pos]
    if short_line.startswith(">") or short_line.startswith("#"):
        errors.append(f"README.md:{short_idx + 1}: short description must not start with `>` or `#`")
    if len(short_line) >= 120:
        errors.append(f"README.md:{short_idx + 1}: short description length {len(short_line)} >= 120 characters")
    # next source line after short description must be blank (own paragraph line)
    if short_idx + 1 < len(raw) and raw[short_idx + 1].strip() != "":
        errors.append(f"README.md:{short_idx + 2}: short description must stand on its own paragraph line")

    # Long description non-empty between short desc and first H2 (目录)
    long_nonempty = [ln for i, ln in pre_lines[pos + 1:] if ln.strip()]
    if not long_nonempty:
        errors.append("README.md: missing non-heading long description between short description and `## 目录`")

    # ToC checks
    if h2_titles and h2_titles[0] != "目录":
        errors.append(f"README.md: first `##` section should be `目录` for Table of Contents, got {h2_titles[0]!r}")
    toc_items = [it for it in h2_items if it[1] == "目录"]
    if not toc_items:
        errors.append("README.md: missing `## 目录` (Table of Contents required for README longer than 100 lines)")
    else:
        toc_idx = toc_items[0][0]
        s, e = section_span(clean, toc_idx, h2_pos)
        toc_text = "\n".join(clean[s:e])
        toc_links = []
        for m in LINK_RE.finditer(toc_text):
            u = m.group(1).strip("<>")
            if u.startswith("#"):
                toc_links.append(u)
        expected = [f"#{slug}" for idx, _title, slug in h2_items if idx != toc_idx]
        if toc_links != expected:
            errors.append(
                "README.md: `## 目录` must link every level-2 section in order (excluding `## 目录` itself).\n"
                f"  got     : {toc_links}\n  expected: {expected}"
            )

    # Required sections
    for req in ("安装", "使用", "参与贡献", "许可"):
        if req not in h2_titles:
            errors.append(f"README.md: missing required section `## {req}`")

    for name in ("安装", "使用"):
        if name in h2_titles:
            idx = next(i for i, t, _ in h2_items if t == name)
            s, e = section_span(raw, idx, h2_pos)
            body = "\n".join(raw[s:e])
            if not any(ln.lstrip().startswith("```") for ln in body.splitlines()):
                errors.append(f"README.md: `## {name}` section must contain fenced code examples")

    if "参与贡献" in h2_titles:
        idx = next(i for i, t, _ in h2_items if t == "参与贡献")
        s, e = section_span(clean, idx, h2_pos)
        body = "\n".join(clean[s:e])
        if "CONTRIBUTING.md" not in body or "issues" not in body.lower():
            errors.append("README.md: `## 参与贡献` must link to `CONTRIBUTING.md` and GitHub Issues")

    if not h2_items or h2_items[-1][1] != "许可":
        errors.append("README.md: `## 许可` (License) must be the last level-2 section in the file")
    else:
        idx = h2_items[-1][0]
        s, e = section_span(clean, idx, h2_pos)
        body = "\n".join(clean[s:e])
        if "Apache-2.0" not in body:
            errors.append("README.md: `## 许可` must state SPDX identifier `Apache-2.0`")
        has_license_link = any(
            m.group(1).strip("<>").split("#", 1)[0] in ("LICENSE", "./LICENSE")
            for m in LINK_RE.finditer(body)
        )
        if not has_license_link:
            errors.append("README.md: `## 许可` must link to local `LICENSE` file")


def default_targets() -> list[Path]:
    targets = [REPO_ROOT / "README.md", REPO_ROOT / "CONTRIBUTING.md"]
    targets += sorted((REPO_ROOT / "docs").rglob("*.md"))
    targets += sorted((REPO_ROOT / "deploy").glob("*/README.md"))
    spec_ex = REPO_ROOT / "spec/examples/README.md"
    if spec_ex.is_file():
        targets.append(spec_ex)
    # Deduplicate while keeping order
    seen = set()
    out = []
    for p in targets:
        r = p.resolve()
        if r not in seen and p.is_file():
            seen.add(r)
            out.append(p)
    return out


def main() -> int:
    args = sys.argv[1:]
    if args and args[0] in ("-h", "--help"):
        print(__doc__)
        return 0
    explicit = bool(args)
    files = [Path(a).resolve() for a in args] if explicit else default_targets()
    errors: list[str] = []
    total_links = 0

    for f in files:
        if not f.is_file():
            errors.append(f"target file does not exist: {f}")
            continue
        total_links += validate_links_and_fences(f, errors)

    readme_path = REPO_ROOT / "README.md"
    should_check_readme = any(f.resolve() == readme_path.resolve() for f in files)
    if should_check_readme and readme_path.is_file():
        validate_readme(readme_path, errors)

    if errors:
        print(f"DOC VALIDATIONS FAILED ({len(errors)} error(s)):", file=sys.stderr)
        for e in errors:
            print(f"  - {e}", file=sys.stderr)
        return 1

    print(
        f"ALL DOC VALIDATIONS PASSED ({len(files)} markdown files, {total_links} local links/anchors checked"
        + (", Standard Readme README checks passed)" if should_check_readme else ")")
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
