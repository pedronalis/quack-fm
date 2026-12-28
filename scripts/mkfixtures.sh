#!/usr/bin/env bash
# Builds the fixture tree that scripts/shots.sh renders from.
# Deterministic: same names, sizes and order on every run, so shots stay comparable.
#
#   scripts/mkfixtures.sh [dir]      # default: $FIXTURES or /tmp/quack-fixtures
#
# Needs ImageMagick (magick), ffmpeg with libx264, python3 and 7z.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEST=${1:-${FIXTURES:-/tmp/quack-fixtures}}
FFMPEG=${FFMPEG:-/usr/bin/ffmpeg}
[ -x "$FFMPEG" ] || FFMPEG=$(command -v ffmpeg)

# Only replace a tree this script built (or an empty path).
if [ -e "$DEST" ] && [ ! -f "$DEST/.quack-fixtures" ] && [ -n "$(ls -A "$DEST" 2>/dev/null)" ]; then
  echo "refused: $DEST exists and was not built by mkfixtures.sh" >&2
  exit 1
fi

WORK=$(mktemp -d "${DEST%/}.new-XXXXXX")
trap 'chmod -R u+rwx "$WORK" 2>/dev/null; rm -rf "$WORK"' EXIT
cd "$WORK"

FONT=${FONT:-$ROOT/assets/fonts/Geist-Regular.ttf}

# --- text --------------------------------------------------------------------
notes='October meeting minutes

Agenda: final report review.
'
report='# Final report

Revenue: 128,400
Cost: 71,200

## Open items

- close the contract
- review the spreadsheet
'
budget='id,name,amount
1,Campaign,1240
2,Landing,380
'

mkdir -p Documents Pictures Preview Projects/2026 Projects/archive Empty NoPermission

printf '%s' "$notes" > notes.md
printf '%s' "$report" > final-report.txt
printf '%s' "$budget" > budget.csv
printf 'fn main() { println!("quack"); }\n' > main.rs

printf '%s' "$notes" > Documents/notes.md
printf '%s' "$report" > Documents/final-report.txt
printf '%s' "$budget" > Documents/budget.csv
printf 'Draft\n' > Documents/draft.txt
printf 'Contract 2026\n' > Documents/contract-2026.txt

printf '%s' "$notes" > Preview/02-text.txt

for i in 1 2 3 4 5 6; do printf 'note %s\n' "$i" > "Projects/note-$i.md"; done
printf 'brief\n' > Projects/2026/brief.md
printf 'plan\n' > Projects/2026/plan.md

# --- images ------------------------------------------------------------------
magick -size 1600x1000 gradient:'#2b5f8a-#d6a35c' \
  -font "$FONT" -fill white -pointsize 64 -gravity center -annotate +0+0 'cover' cover-photo.png

magick -size 900x1200 gradient:'#a3301f-#efe4d2' \
  -font "$FONT" -fill '#2a2a2a' -pointsize 48 -gravity center -annotate +0+0 'poster' poster.png

magick -size 1240x1750 xc:'#f5f2e8' -font "$FONT" -fill '#2a271f' \
  -pointsize 64 -annotate +80+180 'Contract' -annotate +80+248 '2026' \
  -pointsize 26 -annotate +80+420 'Parties: Quack · Studio' \
  -annotate +80+450 'Purpose: services' -annotate +80+480 'Amount: $12,400.00' \
  -annotate +80+1600 'October 2026' contract-2026.png
magick contract-2026.png -density 150 -units PixelsPerInch contract-2026.pdf

for i in 1 2 3; do
  magick -seed "$i" -size 1200x800 plasma:fractal -motion-blur 0x12+35 "Pictures/series-0$i.png"
done
cp poster.png Pictures/poster.png

# --- video -------------------------------------------------------------------
"$FFMPEG" -loglevel error -y -f lavfi -i testsrc2=size=1280x720:rate=24:duration=6 \
  -c:v libx264 -pix_fmt yuv420p -preset veryfast video-demo.mp4

cp cover-photo.png Preview/01-image.png
cp video-demo.mp4 Preview/03-video.mp4
cp contract-2026.pdf Preview/04-contract.pdf

# --- fake home ----------------------------------------------------------------
# Run the app with HOME=$DEST/Home to see a lived-in home folder.
H=Home
MAIN="$H/Documents/Clients/Orbit Press"
mkdir -p "$H/.config" "$H/Desktop" "$H/Downloads" "$H/Pictures" "$H/Music" "$H/Videos"
for d in Clients Courses Finance Legal Personal References Scans Templates; do mkdir -p "$H/Documents/$d"; done
for d in Acme "Birch & Co" Extra Northwind "Orbit Press" "Sunday Studio"; do mkdir -p "$H/Documents/Clients/$d"; done
cat > "$H/.config/user-dirs.dirs" <<'DIRS'
XDG_DESKTOP_DIR="$HOME/Desktop"
XDG_DOWNLOAD_DIR="$HOME/Downloads"
XDG_DOCUMENTS_DIR="$HOME/Documents"
XDG_MUSIC_DIR="$HOME/Music"
XDG_PICTURES_DIR="$HOME/Pictures"
XDG_VIDEOS_DIR="$HOME/Videos"
XDG_TEMPLATES_DIR="$HOME/Documents/Templates"
DIRS
printf 'proposal\n' > "$H/Documents/Templates/Standard proposal.odt"
printf 'contract\n' > "$H/Documents/Templates/Base contract.docx"
mkdir -p "$MAIN/October posts" "$MAIN/Contracts" "$MAIN/Video clips"
for i in $(seq -w 1 48); do printf 'post %s\n' "$i" > "$MAIN/October posts/post-$i.png"; done
for i in $(seq 1 6); do printf 'contract %s\n' "$i" > "$MAIN/Contracts/contract-$i.pdf"; done
# References: links beside plain files, for the link badge.
REF="$H/Documents/References"
printf 'notes\n' > "$REF/meeting-notes.txt"
printf 'brand\n' > "$REF/brand-book.pdf"
# Relative: the tree is built elsewhere and moved into place.
ln -sfn "../Clients/Orbit Press" "$REF/Orbit Press (link)"
ln -sfn "../Clients/Orbit Press/Contracts/contract-1.pdf" "$REF/contract-1 (link).pdf"
for i in $(seq -w 1 12); do printf 'clip %s\n' "$i" > "$MAIN/Video clips/clip-$i.mp4"; done
BOLD=$ROOT/assets/fonts/Geist-SemiBold.ttf
magick -size 2400x3600 xc:'#ecebe6' -fill '#dddcd6' -draw 'rectangle 0,1088 2400,1248' \
  -fill '#bdbcb7' -draw 'circle 1200,1744 1200,2544' -fill none -stroke '#141414' -strokewidth 16 \
  -draw 'circle 1200,1744 1200,2640' -stroke none -fill '#141414' \
  -draw 'polygon 0,3600 0,2656 416,2416 832,2608 1344,2304 1856,2592 2400,2400 2400,3600' \
  -font "$BOLD" -pointsize 560 -annotate +160+770 'ORBIT' \
  -fill '#ecebe6' -pointsize 440 -gravity south -annotate +0+420 'VOL. 08' "$MAIN/cover-volume-08.png"
magick -size 1240x1754 xc:'#efeeea' -font "$BOLD" -fill '#141414' -pointsize 200 -annotate +100+520 'BRIEF' \
  -pointsize 150 -annotate +100+720 'CAMPAIGN' -fill '#6e6e6b' -annotate +100+900 'NOVEMBER' \
  -density 150 -units PixelsPerInch "$WORK/brief-cover.pdf"
# Page 2 is real text, for the search inside files.
python3 - "$WORK/brief-text.pdf" <<'PY'
import sys
lines = ["Deliverables", "6 creatives for Reels and Stories", "3 video scripts"]
body = "BT /F1 22 Tf 72 720 Td 30 TL " + " ".join(f"({l}) '" for l in lines) + " ET"
objs = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        f"<< /Length {len(body)} >>\nstream\n{body}\nendstream", "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
out, offs = b"%PDF-1.4\n", []
for i, o in enumerate(objs):
    offs.append(len(out)); out += f"{i + 1} 0 obj\n{o}\nendobj\n".encode()
x = len(out)
out += f"xref\n0 {len(objs) + 1}\n0000000000 65535 f \n".encode() + b"".join(f"{o:010} 00000 n \n".encode() for o in offs)
out += f"trailer\n<< /Size {len(objs) + 1} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n".encode()
open(sys.argv[1], "wb").write(out)
PY
pdfunite "$WORK/brief-cover.pdf" "$WORK/brief-text.pdf" "$MAIN/brief-november.pdf"
rm -f "$WORK/brief-cover.pdf" "$WORK/brief-text.pdf"
printf '# Script v3\n\n## Hook · 0:00–0:08\nEver opened the app and **could not find** vol. 8?\n\n- hard cut to the cover\n- voice-over comes in here\n- test 2 creatives with the vol. 8 hook\n\n> CTA: join the group\n' > "$MAIN/script-v3.md"
printf 'campaign,spend,clicks,cpl\noct-A,412.80,1204,0.34\noct-B,388.15,1087,0.36\noct-C,297.40,702,0.42\n' > "$MAIN/october-results.csv"
# A 42 s teaser: one still (dusk sky, moon, hills).
magick -size 1280x720 gradient:'#1c1c1c'-'#c9c8c3' -fill '#d9d8d3' -draw 'circle 856,432 856,536' \
  -fill '#161616' -draw 'polygon 0,720 0,504 240,384 440,520 680,416 960,552 1280,440 1280,720' \
  -fill '#0d0d0d' -draw 'polygon 0,720 0,608 320,552 600,640 920,568 1280,648 1280,720' "$WORK/teaser.png"
"$FFMPEG" -loglevel error -y -loop 1 -i "$WORK/teaser.png" -t 42 -r 2 -c:v libx264 -tune stillimage \
  -pix_fmt yuv420p -preset veryfast "$MAIN/teaser-launch.mp4"
rm -f "$WORK/teaser.png"
cat > "$MAIN/logo-orbit.svg" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 200"><defs><pattern id="chk" width="24" height="24" patternUnits="userSpaceOnUse"><rect width="24" height="24" fill="#2d2d2d"/><rect width="12" height="12" fill="#383837"/><rect x="12" y="12" width="12" height="12" fill="#383837"/></pattern></defs><rect width="200" height="200" fill="url(#chk)"/><circle cx="100" cy="100" r="64" fill="#6e6e6b"/><circle cx="100" cy="100" r="78" fill="none" stroke="#efeeea" stroke-width="5"/><text x="100" y="134" text-anchor="middle" font-family="sans-serif" font-weight="700" font-size="92" fill="#efeeea">O</text></svg>
SVG
# OpenDocument with its own preview inside, as LibreOffice saves it.
magick -size 210x297 xc:'#efeeea' -fill '#2b2b2b' -draw 'rectangle 0,0 210,74' \
  -font "$BOLD" -fill '#efeeea' -pointsize 22 -annotate +18+32 'PROPOSAL' -fill '#c9c8c3' -pointsize 34 -annotate +18+66 '2027' \
  -fill '#c4c3be' -draw 'rectangle 18,94 192,98' -draw 'rectangle 18,105 176,109' -draw 'rectangle 18,116 186,120' \
  -fill none -stroke '#b5b4af' -draw 'rectangle 18,150 192,224' -draw 'line 18,199 192,199' -draw 'line 120,150 120,224' \
  "$WORK/odt-thumb.png"
python3 - "$MAIN/proposal-2027.odt" "$WORK/odt-thumb.png" <<'PY'
import sys, zipfile
out, thumb = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w") as z:
    z.writestr(zipfile.ZipInfo("mimetype"), "application/vnd.oasis.opendocument.text")
    z.writestr("META-INF/manifest.xml", '<?xml version="1.0" encoding="UTF-8"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/></manifest:manifest>', zipfile.ZIP_DEFLATED)
    z.writestr("content.xml", '<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Proposal 2027</text:p></office:text></office:body></office:document-content>', zipfile.ZIP_DEFLATED)
    z.write(thumb, "Thumbnails/thumbnail.png")
PY
rm -f "$WORK/odt-thumb.png"
printf 'meeting notes\nOct 8: call with Sam\n\n- finish 3 creatives\n- budget: keep it\n- publish on Friday\n' > "$MAIN/meeting-notes.txt"
head -c 1048576 /dev/urandom > "$MAIN/backup-phone.tar.zst"
touch -d '2026-10-19 14:20' "$MAIN/October posts"
touch -d '2026-10-02 10:00' "$MAIN/Contracts"
touch -d '2026-10-18 19:02' "$MAIN/Video clips"
touch -d '2026-10-19 11:48' "$MAIN/brief-november.pdf"
touch -d '2026-10-19 09:15' "$MAIN/cover-volume-08.png"
touch -d '2026-10-18 22:40' "$MAIN/script-v3.md"
touch -d '2026-10-17 16:00' "$MAIN/october-results.csv"
touch -d '2026-10-16 18:00' "$MAIN/teaser-launch.mp4"
touch -d '2026-10-14 12:00' "$MAIN/logo-orbit.svg"
touch -d '2026-10-10 12:00' "$MAIN/proposal-2027.odt"
touch -d '2026-10-08 12:00' "$MAIN/meeting-notes.txt"
touch -d '2026-10-01 12:00' "$MAIN/backup-phone.tar.zst"
# Tags (tmpfs keeps user.* xattrs on current kernels).
for pair in "October posts:orange" "Video clips:red" "brief-november.pdf:blue" "logo-orbit.svg:green"; do
  setfattr -n user.quack-tags -v "${pair##*:}" "$MAIN/${pair%%:*}" 2>/dev/null || true
done
# Music/Tracks for the audio Quick Look: a 42 s FLAC (24 bits, 48 kHz) with
# tags and a cover, and short files of the other kinds.
TR="$H/Music/Tracks"
mkdir -p "$TR"
magick -background none -density 144 "$MAIN/logo-orbit.svg" -resize 600x600 "$WORK/cover.png"
"$FFMPEG" -loglevel error -y \
  -f lavfi -i "aevalsrc='0.9*sin(2*PI*196*t)*abs(sin(2*PI*0.21*t))*(0.55+0.45*sin(2*PI*1.3*t)):s=48000:d=42'" \
  -i "$WORK/cover.png" -map 0 -map 1 -c:a flac -sample_fmt s32 -bits_per_raw_sample 24 \
  -c:v png -disposition:v attached_pic \
  -metadata title='Teaser track' -metadata artist='Orbit Press' -metadata album='Version 2' \
  "$TR/teaser-track-v2.flac"
rm -f "$WORK/cover.png"
for pair in "intro-theme.flac:3" "narration-v3.wav:2" "ambient-rain.ogg:2" "wrap-up.mp3:2" "sting.wav:1"; do
  "$FFMPEG" -loglevel error -y -f lavfi -i "sine=frequency=330:duration=${pair##*:}" "$TR/${pair%%:*}"
done
touch -d '2026-10-19 10:02' "$TR/teaser-track-v2.flac"
touch -d '2026-10-12 12:00' "$TR/intro-theme.flac"
touch -d '2026-10-18 23:15' "$TR/narration-v3.wav"
touch -d '2026-09-02 12:00' "$TR/ambient-rain.ogg"
touch -d '2026-08-28 12:00' "$TR/sting.wav"
touch -d '2026-08-28 12:00' "$TR/wrap-up.mp3"
# Empty and locked folders for the empty states.
mkdir -p "$H/Documents/Clients/Sunday Studio/Archive" "$H/Documents/Clients/Sunday Studio/Restricted"

# Formats: one file of each kind the pane and Quick Look read inside.
# Its own folder, so the folders the other shots open keep their order.
FMT="$H/Formats"
mkdir -p "$FMT"
python3 -I - "$FMT" <<'PY'
import hashlib, sys, zipfile
fmt = sys.argv[1]
with zipfile.ZipFile(f"{fmt}/family-photos.zip", "w", zipfile.ZIP_DEFLATED) as z:
    for i in range(1, 9):
        z.writestr(f"photos/beach/beach-{i:02}.jpg", bytes(1000 * i))
    z.writestr("photos/readme.txt", "photos from the trip\n")
    z.writestr("photos/family/birthday.png", bytes(52000))
def b(v):
    if isinstance(v, int): return b"i%de" % v
    if isinstance(v, str): v = v.encode()
    if isinstance(v, bytes): return b"%d:%s" % (len(v), v)
    if isinstance(v, list): return b"l" + b"".join(b(x) for x in v) + b"e"
    return b"d" + b"".join(b(k) + b(v[k]) for k in sorted(v)) + b"e"
info = {"name": "distro-26.04", "piece length": 262144, "pieces": bytes(20),
        "files": [{"length": 3_400_000_000, "path": ["distro-26.04-desktop.iso"]},
                  {"length": 1200, "path": ["SHA256SUMS"]},
                  {"length": 830, "path": ["docs", "README.txt"]}]}
torrent = {"announce": "https://torrent.distro.example/announce",
           "announce-list": [["https://torrent.distro.example/announce"], ["udp://tracker.example.org:6969"]],
           "info": info}
open(f"{fmt}/distro.torrent", "wb").write(b(torrent))
PY
mkdir -p "$WORK/proj/project/src" "$WORK/proj/project/docs"
for f in main.rs lib.rs ops.rs; do head -c 4000 /dev/urandom > "$WORK/proj/project/src/$f"; done
printf 'Project\n' > "$WORK/proj/project/docs/README.md"
tar -C "$WORK/proj" -czf "$FMT/project.tar.gz" project
tar -C "$WORK/proj" --zstd -cf "$FMT/backup-project.tar.zst" project
fmt_abs=$(cd "$FMT" && pwd)
(cd "$WORK/proj" && 7z a -bd -bso0 "$fmt_abs/package.7z" project >/dev/null)
rm -rf "$WORK/proj"
cat > "$FMT/guide.md" <<'MD'
# Video script

Version **3** of the script, with the changes from *Monday's* call. The final cut is an `mp4`.

## Structure

1. Hook in the first 5 seconds
2. Problem and proof
3. Offer
   - early bonus
   - 7-day guarantee

> Keep it conversational: nobody buys from an ad.

```sh
ffmpeg -i raw.mov -c:v libx264 -crf 20 final.mp4
```

---

Reviewed by Sam on Oct 14.
MD
cat > "$FMT/diagram.svg" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 400">
  <rect width="640" height="400" fill="#f4f1ea"/>
  <g fill="none" stroke="#1b1b1a" stroke-width="3">
    <rect x="40" y="150" width="140" height="90" rx="14"/>
    <rect x="250" y="60" width="140" height="90" rx="14"/>
    <rect x="250" y="250" width="140" height="90" rx="14"/>
    <rect x="460" y="150" width="140" height="90" rx="14"/>
    <path d="M180 180 L250 110 M180 210 L250 290 M390 105 L460 180 M390 295 L460 210"/>
  </g>
  <circle cx="320" cy="105" r="18" fill="#e0533d"/>
  <circle cx="320" cy="295" r="18" fill="#3d7be0"/>
  <image href="file:///etc/passwd" x="0" y="0" width="10" height="10"/>
</svg>
SVG
# Office files are written by hand: the Quack reads them itself, no office suite.
python3 -I - "$FMT/plan-2027.xlsx" <<'PY'
import sys, zipfile
from xml.sax.saxutils import escape
rows = [["Month", "Revenue", "Cost"], ["January", 12000, 7400], ["February", 13800, 7900],
        ["March", 15100, 8200], ["April", 14600, 8000]]
def cell(ref, v):
    if isinstance(v, str):
        return f'<c r="{ref}" t="inlineStr"><is><t>{escape(v)}</t></is></c>'
    return f'<c r="{ref}"><v>{v}</v></c>'
data = "".join(
    f'<row r="{r + 1}">' + "".join(cell(f"{'ABC'[c]}{r + 1}", v) for c, v in enumerate(row)) + "</row>"
    for r, row in enumerate(rows))
ns = 'xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"'
rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
parts = {
    "[Content_Types].xml": '<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
        '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>',
    "_rels/.rels": f'<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        f'<Relationship Id="rId1" Type="{rel}/officeDocument" Target="xl/workbook.xml"/></Relationships>',
    "xl/workbook.xml": f'<?xml version="1.0" encoding="UTF-8"?><workbook {ns} xmlns:r="{rel}"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>',
    "xl/_rels/workbook.xml.rels": f'<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        f'<Relationship Id="rId1" Type="{rel}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>',
    "xl/worksheets/sheet1.xml": f'<?xml version="1.0" encoding="UTF-8"?><worksheet {ns}><sheetData>{data}</sheetData></worksheet>',
}
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as z:
    for name, text in parts.items():
        z.writestr(name, text)
PY
python3 -I - "$FMT/proposal.docx" <<'PY'
import sys, zipfile
from xml.sax.saxutils import escape
paras = [("Title", "Business proposal"),
         ("", "Three videos for the launch campaign, from script to final edit."),
         ("Heading1", "Scope"), ("", "Script and storyboard."), ("", "One day of shooting."), ("", "Editing and color."),
         ("Heading1", "Budget"), ("", "$18,400, in two payments.")]
def p(style, text):
    ppr = f'<w:pPr><w:pStyle w:val="{style}"/></w:pPr>' if style else ""
    return f'<w:p>{ppr}<w:r><w:t xml:space="preserve">{escape(text)}</w:t></w:r></w:p>'
W = 'xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"'
doc = f'<?xml version="1.0" encoding="UTF-8"?><w:document {W}><w:body>{"".join(p(*x) for x in paras)}</w:body></w:document>'
styles = f'<?xml version="1.0" encoding="UTF-8"?><w:styles {W}>' + "".join(
    f'<w:style w:type="paragraph" w:styleId="{i}"><w:name w:val="{n}"/><w:rPr><w:b/><w:sz w:val="{sz}"/></w:rPr></w:style>'
    for i, n, sz in [("Title", "Title", 56), ("Heading1", "heading 1", 32)]) + '</w:styles>'
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED) as z:
    z.writestr("[Content_Types].xml", '<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>')
    z.writestr("_rels/.rels", '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>')
    z.writestr("word/_rels/document.xml.rels", '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>')
    z.writestr("word/document.xml", doc)
    z.writestr("word/styles.xml", styles)
PY
magick -size 600x900 gradient:'#28324a-#0f1422' -fill '#f4f1ea' -font "$ROOT/assets/fonts/Geist-SemiBold.ttf" \
  -pointsize 64 -gravity north -annotate +0+260 'Moby-Dick' -pointsize 30 -annotate +0+360 'Herman Melville' "$WORK/cover.png"
python3 -I - "$FMT/novel.epub" "$WORK/cover.png" <<'PY'
import sys, zipfile
out, cover = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w") as z:
    z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
    z.writestr("META-INF/container.xml", '<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>')
    z.writestr("OEBPS/content.opf", '<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">moby-dick</dc:identifier><dc:title>Moby-Dick</dc:title><dc:creator>Herman Melville</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="cover" href="img/cover.png" media-type="image/png" properties="cover-image"/><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>')
    z.writestr("OEBPS/c1.xhtml", '<html xmlns="http://www.w3.org/1999/xhtml"><body><p>Call me Ishmael.</p></body></html>')
    z.write(cover, "OEBPS/img/cover.png")
PY
rm -f "$WORK/cover.png"
cp "$ROOT/assets/fonts/Geist-Regular.ttf" "$FMT/Geist-Regular.ttf"
touch -d '2026-10-15 09:30' "$FMT"/*

touch .quack-fixtures
chmod 000 NoPermission
chmod 000 "$H/Documents/Clients/Sunday Studio/Restricted"

# --- swap in -----------------------------------------------------------------
cd /
if [ -e "$DEST" ]; then
  chmod -R u+rwx "$DEST" 2>/dev/null || true
  rm -rf "$DEST"
fi
mv "$WORK" "$DEST"
trap - EXIT
echo "fixtures in $DEST"
