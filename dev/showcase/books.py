#!/usr/bin/env python3
"""Cut one passage out of each book from Project Gutenberg, as a small EPUB that opens at it.

books.py <folder with the downloaded .epub files> <folder for the new ones>
The texts are in the public domain; docs/assets/SOURCES.md lists them.
"""
import html, re, sys, zipfile
from pathlib import Path

# file: title, author, heading, first words of the passage, number of characters
BOOKS = {
    "sierra": ("My First Summer in the Sierra", "John Muir", "June 23", "Oh, these vast, calm, measureless", 9000),
    "rain": ("The Land of Little Rain", "Mary Austin", "The Land of Little Rain", "East away from the Sierras", 9000),
    "north": ("Farthest North", "Fridtjof Nansen", "The Winter Night", "Nothing more wonderfully beautiful", 9000),
    "jungle": ("The Jungle Book", "Rudyard Kipling", "Mowgli’s Brothers", "It was seven o’clock", 9000),
    "tea": ("The Book of Tea", "Okakura Kakuzō", "The Cup of Humanity", "Tea began as a medicine", 9000),
    "letters": ("The Letters of a Post-Impressionist", "Vincent van Gogh", "Saint-Rémy, 1889", "The whole of my ambition is at present", 9000),
}
STYLE = """h1{font-weight:500;font-size:1.9em;line-height:1.15;margin:.2em 0 .15em;text-align:left;hyphens:none}
.by{margin:0 0 1.6em;opacity:.65;text-align:left;text-indent:0}p{margin:0;text-indent:1.4em}
.first{text-indent:0}.first::first-letter{font-size:3.1em;line-height:.8;float:left;padding:.06em .08em 0 0}"""


def passage(path, start, length):
    with zipfile.ZipFile(path) as z:
        text = " ".join(z.read(n).decode("utf-8", "replace") for n in z.namelist() if n.endswith("html"))
    text = re.sub(r"(?s)<(style|head|script)\b.*?</\1>", "", text)
    text = re.sub(r"<span[^>]*pagenum[^>]*>.*?</span>|<sup.*?</sup>", "", text)
    text = re.sub(r"</(p|h\d|div)>", "\n\n", text)
    text = html.unescape(re.sub(r"<[^>]+>", "", text))
    text = "\n\n".join(re.sub(r"\s+", " ", p).strip() for p in re.split(r"\n\s*\n", text))
    at = text.find(start)
    if at < 0:
        sys.exit(f"books.py: {path} has no passage {start!r}")
    return [p.strip() for p in text[at : at + length].split("\n\n")[:-1] if p.strip()]


def write(path, title, author, heading, paragraphs):
    e = html.escape
    body = "".join(f'<p{" class=\"first\"" if i == 0 else ""}>{e(p)}</p>' for i, p in enumerate(paragraphs))
    page = (f'<?xml version="1.0" encoding="utf-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head>'
            f"<title>{e(heading)}</title><style>{STYLE}</style></head><body><h1>{e(heading)}</h1>"
            f'<p class="by">{e(author)}</p>{body}</body></html>')
    opf = (f'<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="i">'
           f'<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="i">{path.stem}</dc:identifier>'
           f"<dc:title>{e(title)}</dc:title><dc:creator>{e(author)}</dc:creator><dc:language>en</dc:language>"
           f'<meta property="dcterms:modified">2026-01-01T00:00:00Z</meta></metadata><manifest>'
           f'<item id="p" href="p.xhtml" media-type="application/xhtml+xml"/>'
           f'<item id="n" href="n.xhtml" media-type="application/xhtml+xml" properties="nav"/></manifest>'
           f'<spine><itemref idref="p"/></spine></package>')
    nav = (f'<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><head><title/></head>'
           f'<body><nav epub:type="toc"><ol><li><a href="p.xhtml">{e(heading)}</a></li></ol></nav></body></html>')
    box = ('<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">'
           '<rootfiles><rootfile full-path="b.opf" media-type="application/oebps-package+xml"/></rootfiles></container>')
    with zipfile.ZipFile(path, "w") as z:
        z.writestr("mimetype", "application/epub+zip")
        for name, data in (("META-INF/container.xml", box), ("b.opf", opf), ("n.xhtml", nav), ("p.xhtml", page)):
            z.writestr(name, data, zipfile.ZIP_DEFLATED)


if __name__ == "__main__":
    source, target = map(Path, sys.argv[1:3])
    for name, (title, author, heading, start, length) in BOOKS.items():
        text = passage(source / f"{name}.epub", start, length)
        write(target / f"{name}.epub", title, author, heading, text)
        print(name, len(text), text[0][:150])
