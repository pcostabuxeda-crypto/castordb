"""Builds the translated home pages from index.html and i18n/<lang>.json.

    python i18n/build.py            write <lang>/index.html and its two images
    python i18n/build.py --missing  list the English texts without a translation

index.html is the only page to edit by hand: markup, styles and links are copied
as they are and only text changes. Each JSON file maps an English text to its
translation. Tags appear there without attributes, in the same order per tag.
The build stops if a text is missing, unused or has different tags.
"""

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = "https://www.castordb.dev/"
# Folder: (hreflang, thousands separator, decimal separator)
LANGS = {
    "es": ("es", ".", ","),
    "ca": ("ca", ".", ","),
    "fr": ("fr", "\u202f", ","),
    "de": ("de", ".", ","),
    "pt": ("pt-BR", ".", ","),
    "zh": ("zh-Hans", ",", "."),
}
IMAGES = ["assets/readme-banner.svg", "assets/benchmarks.svg"]
INLINE = {"a", "strong", "code", "kbd", "span"}
# Texts set by the page's script.
SCRIPT = ["Download for ", "Different chip?", "Free and open source (MIT).", "Copied!", "Copy"]
# Names, keys and versions that read the same in every language.
SAME = re.compile(
    r"SQLite|PostgreSQL|DuckDB|HeidiSQL|DBeaver( CE)?|DB Browser for SQLite|TablePlus|DataGrip|Beekeeper Studio|"
    r"CastorDB|Castor<(span|tspan)>DB</(span|tspan)>|<svg/>( GitHub)?|GitHub( Sponsors)?|SQL|Linux|Electron|"
    r"Rust, Iced|Java, Eclipse|(Windows|Linux) x64|macOS (Intel|Apple Silicon)|<kbd>[\w+]+</kbd>( / <kbd>[\w+]+</kbd>)*|"
    r"EN|English|Español|Català|Français|Deutsch|Português \(Brasil\)|简体中文|"
    r"[\d.]+( CE| \+ develop)?|SELECT .*"
)
NUMBER = re.compile(r"([\d,]+)(\.\d+)?( s| MiB)")
OPAQUE = re.compile(r"<!--.*?-->|<(script|style|svg|pre|title|video)\b.*?</\1>", re.S)
TOKEN = re.compile(r"(<[^>]*>)")


def tag_name(tag):
    return re.match(r"</?([\w:]+)", tag).group(1)


class Translator:
    def __init__(self, table, thousands, decimal):
        self.table, self.thousands, self.decimal = table, thousands, decimal
        self.used, self.missing = set(), []

    def text(self, english):
        """The translation of a normalized text."""
        if english in self.table:
            self.used.add(english)
            return self.table[english]
        if number := NUMBER.fullmatch(english):
            whole = number[1].replace(",", self.thousands)
            return whole + (number[2] or "").replace(".", self.decimal) + number[3]
        if not SAME.fullmatch(english) and english not in self.missing:
            self.missing.append(english)
        return english

    def segment(self, html):
        """Translates one run of text and inline tags, keeping tag attributes."""
        body = html.strip()
        if not body:
            return html
        images, tags = [], {}

        def strip_svg(match):
            images.append(match[0])
            return "<svg/>"

        def strip_attributes(match):
            tags.setdefault(tag_name(match[0]), []).append(match[0])
            return f"<{tag_name(match[0])}>"

        plain = re.sub(r"<svg\b.*?</svg>", strip_svg, body, flags=re.S)
        plain = re.sub(r"<\w[^>]*(?<!/)>", strip_attributes, plain)
        plain = re.sub(r"\s+", " ", plain)
        translated = self.text(plain)
        if translated == plain:
            return html
        shape = lambda text: sorted(re.findall(r"<[^>]*>", text))
        if shape(plain) != shape(translated):
            raise SystemExit(f"Different tags in the translation of: {plain}")
        translated = translated.replace("<svg/>", "\0")
        translated = re.sub(r"<(\w+)>", lambda m: tags[m[1]].pop(0), translated)
        translated = re.sub("\0", lambda _: images.pop(0), translated)
        start = len(html) - len(html.lstrip())
        return html[:start] + translated + html[len(html.rstrip()) :]

    def run(self, html):
        """A run without loose text is several texts, one per inline element."""
        parts, depth, start, loose = [], 0, 0, False
        for token in re.finditer(r"<svg\b.*?</svg>|<[^>]*>|[^<]+", html, re.S):
            piece = token[0]
            if piece.startswith("<svg"):
                continue
            if piece.startswith("</"):
                depth -= 1
                if depth == 0:
                    parts.append((start, token.end()))
            elif piece.startswith("<"):
                if depth == 0:
                    start = token.start()
                depth += 1
            elif depth == 0 and piece.strip():
                loose = True
        if loose or not parts:
            return self.segment(html)
        out, at = "", 0
        for start, end in parts:
            element = html[start:end]
            opening = re.match(r"<[^>]*>", element)[0]
            closing = f"</{tag_name(opening)}>"
            inner = element[len(opening) : -len(closing)]
            if tag_name(opening) not in ("code", "kbd"):
                inner = self.run(inner)
            out += html[at:start] + opening + inner + closing
            at = end
        return out + html[at:]

    def attributes(self, tag):
        names = r'(\b(?:alt|aria-label)=")([^"]*)"'
        if re.search(r'(name|property)="(description|og:title|og:description|og:image:alt)"', tag):
            names = r'(\bcontent=")([^"]*)"'
        return re.sub(names, lambda m: f'{m[1]}{self.text(m[2])}"', tag)

    def html(self, page):
        out, run, at = [], "", 0

        def flush():
            nonlocal run
            out.append(self.run(run))
            run = ""

        while at < len(page):
            opaque = OPAQUE.match(page, at)
            if opaque and not (opaque[1] == "svg" and "<symbol" not in opaque[0]):
                flush()
                block = opaque[0]
                if opaque[1] == "title":
                    block = f"<title>{self.text(block[7:-8])}</title>"
                elif opaque[1] == "video":
                    block = re.sub(r"<video[^>]*>", lambda m: self.attributes(m[0]), block)
                    block = re.sub(r"(<a [^>]*>)(.*?)(</a>)", lambda m: m[1] + self.text(m[2]) + m[3], block)
                out.append(block)
                at = opaque.end()
            elif opaque:
                run += opaque[0]
                at = opaque.end()
            elif page[at] == "<":
                end = page.index(">", at) + 1
                tag = page[at:end]
                if not tag.startswith("<!") and tag_name(tag) in INLINE:
                    run += self.attributes(tag)
                else:
                    flush()
                    out.append(self.attributes(tag))
                at = end
            else:
                end = page.find("<", at)
                end = len(page) if end < 0 else end
                run += page[at:end]
                at = end
        flush()
        return "".join(out)

    def script(self, page):
        head, code = page.rsplit("<script>", 1)
        for english in SCRIPT:
            if english not in code:
                raise SystemExit(f"The page script no longer has: {english}")
            code = code.replace(f"'{english}'", json.dumps(self.text(english), ensure_ascii=False))
            if english not in ("Copy", "Copied!", "Download for "):
                code = code.replace(english, self.text(english).replace("'", "\\'"))
        return head + "<script>" + code

    def image(self, svg):
        text = lambda m: m[1] + self.segment(m[2]) + m[3]
        return re.sub(r"(<text\b[^>]*>)(.*?)(</text>)", text, svg, flags=re.S)


def localize(folder, source):
    hreflang, thousands, decimal = LANGS[folder]
    table = json.loads((ROOT / "i18n" / f"{folder}.json").read_text(encoding="utf-8"))
    translator = Translator(table, thousands, decimal)
    page = translator.script(translator.html(source))
    images = {name: translator.image((ROOT / name).read_text(encoding="utf-8")) for name in IMAGES}
    if unused := set(table) - translator.used:
        translator.missing += [f"UNUSED {text}" for text in sorted(unused)]

    page = page.replace('<html lang="en">', f'<html lang="{hreflang}">')
    page = page.replace(f'rel="canonical" href="{SITE}"', f'rel="canonical" href="{SITE}{folder}/"')
    page = page.replace(f'property="og:url" content="{SITE}"', f'property="og:url" content="{SITE}{folder}/"')
    page = page.replace(' aria-current="page"', "").replace(
        f'href="/{folder}/" hreflang', f'href="/{folder}/" aria-current="page" hreflang'
    )
    page = page.replace('<span id="language">EN</span>', f'<span id="language">{folder.upper()}</span>')
    for name in IMAGES:
        page = page.replace(f'"{name}"', f'"/{folder}/{Path(name).name}"')
    page = re.sub(r'"assets/', '"/assets/', page)
    page = page.replace("<!DOCTYPE html>\n", "<!DOCTYPE html>\n<!-- Generated by i18n/build.py from index.html. Do not edit. -->\n", 1)
    return translator.missing, page, images


def main():
    source = (ROOT / "index.html").read_text(encoding="utf-8")
    results = {folder: localize(folder, source) for folder in LANGS}
    failed = False
    for folder, (missing, _, _) in results.items():
        for text in missing:
            failed = True
            print(f"{folder}: {text}")
    if failed or "--missing" in sys.argv:
        raise SystemExit(1 if failed else 0)
    for folder, (_, page, images) in results.items():
        (ROOT / folder).mkdir(exist_ok=True)
        (ROOT / folder / "index.html").write_text(page, encoding="utf-8", newline="\n")
        for name, svg in images.items():
            (ROOT / folder / Path(name).name).write_text(svg, encoding="utf-8", newline="\n")
    print("Built", ", ".join(LANGS))


if __name__ == "__main__":
    main()
