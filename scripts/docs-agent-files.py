#!/usr/bin/env python3
"""Adds the files AI agents read to the built book. Run after `mdbook build`.

For every page docs/SUMMARY.md lists, it:
- writes the page's Markdown next to its HTML (guide/getting-started.md);
- gives the HTML page its own description, a canonical link, and links to the
  Markdown and to llms.txt;
- writes llms.txt (the pages and the plugin configuration schemas, one line
  each) and llms-full.txt (every page in one file) at the book's root.

It exits 1 when a page, or the markup it edits in mdBook's HTML, is missing,
so an mdBook upgrade that changes its output fails the build.
"""

import argparse
import glob
import html
import json
import os
import posixpath
import re
import shutil
import sys

ENTRY = re.compile(r"^(\s*)(?:[-*] )?\[(.+?)\]\((.+?\.md)\)\s*$")
FENCE = re.compile(r"^\s*(```|~~~)")
BLOCK_START = re.compile(r"^(#|>|\||<|!\[|([-*+]|\d+\.)\s|---)")
LIST_ITEM = re.compile(r"^([-*+]|\d+\.)\s+")
DESCRIPTION_META = re.compile(r'<meta name="description" content="[^"]*">')
SOCIAL_META = re.compile(
    r'(<meta (?:property="og:description"|name="twitter:description") content=")[^"]*(">)'
)


class Failure(Exception):
    pass


def parse_summary(path):
    """Returns [(part title or None, [(depth, title, page path)])]."""
    sections = [(None, [])]
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if line.startswith("# ") and line.strip() != "# Summary":
                sections.append((line[2:].strip(), []))
                continue
            m = ENTRY.match(line)
            if m:
                depth = len(m.group(1).expandtabs(2)) // 2
                sections[-1][1].append((depth, m.group(2), m.group(3)))
    return [s for s in sections if s[1]]


def plain(text):
    """Markdown inline syntax to plain text."""
    spans = []

    def keep(m):
        spans.append(m.group(1))
        return f"\0{len(spans) - 1}\0"

    text = re.sub(r"`([^`]*)`", keep, text)
    text = re.sub(r"!\[[^\]]*\]\([^)]*\)", "", text)
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"\[([^\]]+)\]\[[^\]]*\]", r"\1", text)
    text = re.sub(r"(\*\*|__)(.+?)\1", r"\2", text)
    text = re.sub(r"(?<![\w*])\*(?!\s)(.+?)(?<!\s)\*(?![\w*])", r"\1", text)
    text = re.sub(r"\0(\d+)\0", lambda m: spans[int(m.group(1))], text)
    return re.sub(r"\s+", " ", text).strip()


def lead(markdown):
    """The first paragraph of prose, with the list it introduces when it ends
    with a colon. Headings, quotes, tables and code are skipped."""
    para, items, in_fence, state = [], [], False, "seek"
    for line in markdown.splitlines():
        if FENCE.match(line):
            if state != "seek":
                break
            in_fence = not in_fence
            continue
        stripped = line.strip()
        if in_fence:
            continue
        if state == "seek":
            if stripped and not BLOCK_START.match(stripped):
                para.append(stripped)
                state = "para"
        elif state == "para":
            if stripped and not BLOCK_START.match(stripped):
                para.append(stripped)
            elif para[-1].endswith(":") and (not stripped or LIST_ITEM.match(stripped)):
                state = "list"
                if stripped:
                    items.append(LIST_ITEM.sub("", stripped, count=1))
            else:
                break
        elif LIST_ITEM.match(stripped):
            items.append(LIST_ITEM.sub("", stripped, count=1))
        elif stripped and items and line[:1].isspace():
            items[-1] += " " + stripped
        elif stripped or items:
            break
    text = plain(" ".join(para))
    if items:
        parts = [plain(i).rstrip(",;. ").removesuffix(" and").rstrip(",") for i in items]
        text += " " + "; ".join(parts) + "."
    return text


def shorten(text, limit=200):
    if len(text) <= limit:
        return text
    cut = text.rfind(". ", 0, limit)
    if cut > limit // 3:
        return text[: cut + 1]
    return text[: text.rfind(" ", 0, limit)].rstrip(",;:") + "…"


def absolute_links(markdown, page, base):
    """Relative links of a page made absolute, outside code blocks."""
    page_dir = posixpath.dirname(page)

    def resolve(target):
        if re.match(r"^([a-z]+:|#|/)", target):
            return target
        return f"{base}/{posixpath.normpath(posixpath.join(page_dir, target))}"

    out, in_fence = [], False
    for line in markdown.splitlines():
        if FENCE.match(line):
            in_fence = not in_fence
        elif not in_fence:
            line = re.sub(
                r"\]\(([^)\s]+)\)", lambda m: f"]({resolve(m.group(1))})", line
            )
            line = re.sub(
                r"^(\s*\[[^\]]+\]:\s*)(\S+)",
                lambda m: m.group(1) + resolve(m.group(2)),
                line,
            )
        out.append(line)
    return "\n".join(out)


def html_page_url(page, base):
    rel = page[: -len(".md")] + ".html"
    if rel == "index.html" or rel.endswith("/index.html"):
        rel = rel[: -len("index.html")]
    return f"{base}/{rel}"


def replace_once(pattern, repl, text, what, page):
    new, n = (
        pattern.subn(repl, text, count=1)
        if isinstance(pattern, re.Pattern)
        else (text.replace(pattern, repl, 1), text.count(pattern))
    )
    if n != 1:
        raise Failure(f"{page}: expected one {what} in its HTML, found {n}")
    return new


def edit_html(book, page, description, base):
    path = os.path.join(book, page[: -len(".md")] + ".html")
    if not os.path.isfile(path):
        raise Failure(f"{page}: no {path}")
    with open(path, encoding="utf-8") as f:
        text = f.read()
    if 'rel="canonical"' in text:
        raise Failure(f"{page}: its HTML has a canonical link already; run mdbook build first")
    attr = html.escape(description, quote=True)
    name = posixpath.basename(page)
    llms = "../" * page.count("/") + "llms.txt"
    text = replace_once(
        DESCRIPTION_META,
        f'<meta name="description" content="{attr}">',
        text,
        "description meta tag",
        page,
    )
    text = SOCIAL_META.sub(lambda m: m.group(1) + attr + m.group(2), text)
    text = replace_once(
        "</head>",
        f'<link rel="canonical" href="{html_page_url(page, base)}">\n'
        f'<link rel="alternate" type="text/markdown" href="{name}">\n</head>',
        text,
        "</head>",
        page,
    )
    text = replace_once(
        "</main>",
        f'<p class="agent-links"><small><a href="{name}">This page in Markdown</a>'
        f' · <a href="{llms}">Every page, for AI agents (llms.txt)</a></small></p>\n</main>',
        text,
        "</main>",
        page,
    )
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def schemas(plugins, base):
    """[(plugin, schema URL, description)] for plugins/*/config-schema.json."""
    out = []
    for path in sorted(glob.glob(os.path.join(plugins, "*", "config-schema.json"))):
        name = os.path.basename(os.path.dirname(path))
        with open(path, encoding="utf-8") as f:
            schema = json.load(f)
        about = schema.get("description") or schema.get("title") or name
        about = shorten(plain(about.split("\n\n")[0]))
        out.append((name, f"{base}/rulesets/schemas/{name}.json", about))
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--src", default="docs")
    parser.add_argument("--book", default="book")
    parser.add_argument("--plugins", default="plugins")
    parser.add_argument("--base", default="https://docs.barbacane.dev")
    args = parser.parse_args()
    base = args.base.rstrip("/")

    sections = parse_summary(os.path.join(args.src, "SUMMARY.md"))
    pages, descriptions = {}, {}
    for _, entries in sections:
        for _, title, page in entries:
            src = os.path.join(args.src, page)
            if not os.path.isfile(src):
                raise Failure(f"SUMMARY.md names {page}, which does not exist")
            with open(src, encoding="utf-8") as f:
                pages[page] = f.read()
            descriptions[page] = shorten(lead(pages[page])) or title

    for page, markdown in pages.items():
        dest = os.path.join(args.book, page)
        os.makedirs(os.path.dirname(dest) or ".", exist_ok=True)
        shutil.copyfile(os.path.join(args.src, page), dest)
        edit_html(args.book, page, descriptions[page], base)

    intro_page = sections[0][1][0][2]
    summary = lead(pages[intro_page])
    llms = [
        "# Barbacane",
        "",
        f"> {summary}",
        "",
        f"Each link is a page of {base} in Markdown; the same path ending in"
        " `.html` is the page for people. "
        f"[llms-full.txt]({base}/llms-full.txt) holds every page in one file."
        " A plugin's `config` in a spec is checked at compile time against the"
        " plugin's JSON Schema, listed under Plugin configuration schemas.",
        "",
    ]
    for part, entries in sections:
        llms += [f"## {part or 'Overview'}", ""]
        for depth, title, page in entries:
            llms.append(
                f"{'  ' * depth}- [{title}]({base}/{page}): {descriptions[page]}"
            )
        llms.append("")
    llms += ["## Plugin configuration schemas", ""]
    for name, url, about in schemas(args.plugins, base):
        llms.append(f"- [{name}]({url}): {about}")
    llms += [
        "",
        "## Optional",
        "",
        "- [Source code](https://github.com/barbacane-dev/barbacane): the gateway,"
        " the CLI, the control plane and the official plugins",
        "- [Website](https://barbacane.dev/llms.txt): licensing, pricing and the blog",
        "",
    ]
    with open(os.path.join(args.book, "llms.txt"), "w", encoding="utf-8") as f:
        f.write("\n".join(llms))

    full = [
        "# Barbacane Documentation",
        "",
        f"> {summary}",
        "",
        f"Every page of {base}, in the order of its table of contents.",
    ]
    for page, markdown in pages.items():
        full += [
            "",
            "---",
            "",
            f"Source: {html_page_url(page, base)}",
            "",
            absolute_links(markdown, page, base).rstrip(),
        ]
    with open(os.path.join(args.book, "llms-full.txt"), "w", encoding="utf-8") as f:
        f.write("\n".join(full) + "\n")

    print(f"agent files: {len(pages)} pages, llms.txt, llms-full.txt")


if __name__ == "__main__":
    try:
        main()
    except Failure as e:
        print(f"error: {e}", file=sys.stderr)
        sys.exit(1)
