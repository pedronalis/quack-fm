<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="site/assets/duck-white.svg">
    <img alt="Quack" src="site/assets/duck-black.svg" width="104">
  </picture>
</p>

<p align="center"><b>English</b> · <a href="README.pt-BR.md">Português</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/quack-fm/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/pedronalis/quack-fm?style=flat-square&logo=github&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#build-from-source"><img alt="Rust and egui" src="https://img.shields.io/badge/Rust-egui-27272a?style=flat-square&logo=rust&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="GPL-3.0 license" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Support Quack on Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support%20Quack-27272a?style=flat-square&logo=ko-fi&labelColor=0b0b0c"></a>
</p>

# Quack: file manager for Linux with column view and Quick Look

Quack browses files in columns, like the Finder on a Mac. Press Space and the selected picture, video, PDF or document opens in a preview window, without starting another program. Search finds files by name on every disk you index, and looks for text inside files and PDFs.

```sh
curl -fsSL https://raw.githubusercontent.com/pedronalis/quack-fm/main/install.sh | sh
```

<p align="center"><img alt="Quack in column view: the sidebar, three columns of folders and a painting previewed on the right" src="site/assets/columns.webp" width="900"></p>

It's one binary of about 28 MB, written in Rust with egui. GPL-3.0-or-later, no ads, no telemetry. The app only goes online by itself if you turn on the notice for new versions.

> [!WARNING]
> Quack is beta, and it moves, renames and deletes real files. Keep a backup. Ctrl+Z undoes a move, a copy, a rename or a trip to the trash. It can't bring back a file you replaced or deleted for good.

## Install

The command above downloads the latest release (about 12 MB), checks its SHA-256 and installs it in `~/.local`, without root. If a library is missing, it changes nothing and prints the command that installs it on your distribution. Run it again to update.

Your current file manager stays the default. To open folders and "Show in folder" with Quack instead:

```sh
curl -fsSL https://raw.githubusercontent.com/pedronalis/quack-fm/main/install.sh | sh -s -- --default
```

| Option | What it does |
|---|---|
| `--default` | Opens folders and "Show in folder" with Quack, and remembers what opened them before |
| `--undo-default` | Gives both back to the previous file manager |
| `--uninstall` | Removes Quack and keeps your settings |

The installer and the app were tested in clean containers of Ubuntu 22.04 and 24.04, Debian 13, Fedora 44, Arch and openSUSE Tumbleweed. My own machine runs Fedora with Hyprland, so that's where Quack gets daily use.

### Requirements

- x86-64 Linux with glibc 2.35 or newer (Ubuntu 22.04, Debian 12 and Fedora 36 onwards)
- Wayland or X11, with OpenGL
- GStreamer with the "good" plugins, for video and audio

H.264 video needs one more package on most distributions:

| Distribution | Package |
|---|---|
| Ubuntu, Debian | `gstreamer1.0-libav` |
| Fedora | `gstreamer1-plugin-openh264 gstreamer1-plugins-bad-free` |
| Arch | `gst-libav` |
| openSUSE | `gstreamer-plugins-bad` |

## Four views, tabs and two panes

`Ctrl+1` to `Ctrl+4` switch between columns, list, icons and gallery. The panel on the right shows the preview and the details of what's selected, and `Alt+P` hides it. `Ctrl+T` opens a tab and `F3` puts two folders side by side, with a command that compares them.

<p align="center"><img alt="Gallery view: a large painting on top and a strip of thumbnails below" src="site/assets/gallery.webp" width="900"></p>

Lists and icons can be grouped by kind or date, and each folder remembers its choice. In the icon view, a folder with pictures shows two of them on its cover.

There's a dark theme and a light one. Settings also has text size, density, interface scale up to 200% and high contrast.

<p align="center"><img alt="Icon view in the light theme, with a folder of paintings and one of them previewed on the right" src="site/assets/light.webp" width="900"></p>

## Press Space to preview

The arrow keys go to the next file without closing the window.

| | What you see |
|---|---|
| Pictures | PNG, JPEG, GIF, WebP, SVG, TIFF, BMP, EXR and others. HEIC, AVIF, JPEG XL, PSD, XCF and camera RAW go through ImageMagick |
| Video and audio | Playback with volume and speed, in whatever formats your GStreamer plugins read |
| PDF and comics (CBZ, CBR) | Page by page |
| Word, Writer, PowerPoint, Impress, RTF | The text with its headings, lists and tables. Not the page layout |
| Excel, Calc, CSV | A table, one per sheet |
| Text, code, Markdown | Syntax colors, and Markdown already formatted |
| ZIP, TAR, 7z, RAR, ISO | The files inside, without extracting |
| EPUB, fonts, torrents | Cover, title and author; a sample of the font; the files and trackers |

Each file opens in a separate process that can't read your other files or use the network. Linux enforces that through Landlock, on kernel 5.13 or newer. Without Landlock, the preview opens inside the app.

<p align="center"><img alt="Quick Look showing a painting in a large window over the file list" src="site/assets/quick-look.webp" width="900"></p>

## Search

`Ctrl+F` finds names in an index that Quack builds in the background and keeps up to date while it's open. You choose the folders and disks. Filters can be typed or picked from menus:

```
invoice kind:pdf date:year
kind:image size:>10mb tag:red
ext:rs -target
```

<p align="center"><img alt="Search results for large pictures, across every indexed folder" src="site/assets/search.webp" width="900"></p>

The Content field looks inside text files with ripgrep and inside PDFs with pdftotext, and tells you the PDF page. It reads the files when you search and stores nothing.

## Tags, undo and trash

Tags are saved in the file itself, in the `user.quack-tags` extended attribute. They stay when you rename the file, copy it or move it to another disk. FAT and exFAT have no extended attributes, so the tags are lost there.

The undo history is saved to disk, so you can close Quack, open it the next day and press `Ctrl+Z`. The trash is the one your desktop already uses, and restoring puts the file back where it was. With "Verify copies" on, Quack compares each copied file with the original using BLAKE3.

## Quick actions

Right-click one or more files:

| | Actions |
|---|---|
| Pictures | Convert to JPEG, PNG, WebP, AVIF or PDF, compress, optimize without loss, upscale, remove the background, remove the metadata, copy the text in the picture |
| Video and audio | Convert to MP4, GIF, MP3, FLAC or OGG, compress, normalize the volume, make a 720p proxy for editing |
| PDF | Merge, extract pages, compress, turn the pages into PNG or CBZ, copy the text of a scan |
| Any file | Send to a phone: point its camera at the code on the screen and it downloads the file over the same network. Compress and extract, with a password if you want. With several selected, `F2` renames them in bulk |
| Folders | Find duplicates |

You can add your own in Settings, under Actions, and give each one a shortcut. This one saves the audio of a video next to it:

```
ffmpeg -i %f -vn %n.mp3
```

`%f` runs the command once per file and `%F` runs it once with all of them. `%n` is the path without the extension, `%d` is the folder and `%%` is a percent sign. No shell is involved, so a file name with spaces or quotes is still one argument.

## Disks and servers

Quack mounts, unlocks, renames, formats, checks and safely removes external disks through udisks2. It refuses to format or repair an internal disk. An ISO opens as a disk, and an image can be written to a USB drive.

With GVfs installed, `Ctrl+K` connects to `smb://`, `sftp://`, `ftp://`, `dav://` and `davs://` addresses.

## Open and Save dialogs

Quack can also be the window that other apps show when you open or save a file. The installer doesn't set this up, because the choice sits in a file that also controls screen sharing. By hand, it takes three steps.

1. Register Quack with the portal:

   ```sh
   raw=https://raw.githubusercontent.com/pedronalis/quack-fm/main/packaging
   name=org.freedesktop.impl.portal.desktop.quack.service
   services=~/.local/share/dbus-1/services
   curl -fsSL $raw/quack.portal | sudo tee /usr/share/xdg-desktop-portal/portals/quack.portal
   mkdir -p $services
   curl -fsSL $raw/$name | sed "s|@QUACK_BIN@|$HOME/.local/bin/quack|" > $services/$name
   ```

2. Find the `portals.conf` your desktop uses, such as `~/.config/xdg-desktop-portal/hyprland-portals.conf`, and add this line under `[preferred]`:

   ```ini
   org.freedesktop.impl.portal.FileChooser=quack
   ```

   Only the first file found counts. If you have none in `~/.config`, start from a copy of the one in `/usr/share/xdg-desktop-portal/`, or screen sharing may stop working.

3. Restart the portal with `systemctl --user restart xdg-desktop-portal`.

Firefox also needs `widget.use-xdg-desktop-portal.file-picker` set to `1` in `about:config`, and GTK 3 apps need `GTK_USE_PORTAL=1`. On Hyprland, float the window with a rule for the class `quack-picker`.

To go back, change that line to `gtk`, delete the two files from step 1 and restart the portal.

## Shortcuts

| Keys | Action |
|---|---|
| `Space` | Quick Look |
| Arrows, `Enter` | Move and open |
| `Ctrl+↑`, `Backspace` | Parent folder |
| `Ctrl+[`, `Ctrl+]` | Back and forward |
| `Ctrl+L` | Go to a folder |
| `Ctrl+F` | Search |
| `Ctrl+Shift+P` | Command palette |
| `Ctrl+T`, `Ctrl+W`, `Ctrl+Tab` | New tab, close it, next tab |
| `Ctrl+N` | New window |
| `F3` | Two panes |
| `F2` | Rename |
| `Ctrl+Shift+N` | New folder |
| `Ctrl+Alt+N` | Group the selection into a folder |
| `Ctrl+D` | Duplicate |
| `Delete`, `Shift+Delete` | Trash, delete for good |
| `Ctrl+Z`, `Ctrl+Shift+Z` | Undo and redo |
| `Ctrl+H` | Hidden files |
| `Ctrl+I` | Info |
| `Ctrl+,` | Settings |

Most of them can be changed in Settings, under Keyboard. That's also where you turn on moving with H, J, K and L.

## Optional tools

Quack calls these programs when they're installed. When one is missing, only what needs it stops working, and the message says its name.

| Program | Used for |
|---|---|
| poppler (`pdftoppm`, `pdftotext`) | PDF previews and search inside PDFs |
| ripgrep (`rg`) | Search inside files |
| ImageMagick | HEIC, AVIF, PSD and RAW previews, picture conversions |
| FFmpeg | Video and audio actions |
| 7-Zip (`7z`), `unrar` | 7z, RAR and archives with a password |
| Tesseract | Copy the text in a picture |
| ExifTool | Remove metadata |
| `jpegoptim`, `oxipng`, `avifenc`, Ghostscript | Optimize pictures, write AVIF, compress PDFs |
| [rembg](https://github.com/danielgatis/rembg) | Remove the background |
| [Upscayl](https://upscayl.org) | Upscale |
| `git` | Git status next to file names |
| `secret-tool` (libsecret) | Remember server passwords |

## Known limitations

- x86-64 only. There's no ARM build yet.
- Replacing a file deletes the old one right away. It doesn't go to the trash, and undo can't bring it back. The same goes for files replaced when you merge two folders.
- Video and audio play inside the app, not in the separate process the other previews use. Be careful with files you don't trust.
- A video that only your graphics card can decode plays, but gets no thumbnail: the separate process has no access to the card.
- The index takes space. Mine has 3 million files and folders and weighs 1.75 GB.
- The interface is in English and Portuguese only.
- I haven't tested it with a screen reader.
- There's no admin mode, so files that need root stay read-only.
- Sending to a phone goes over your local network without encryption. Don't use it on a network you share with strangers.

## New versions

Quack doesn't update itself. In Settings, under About, you can turn on a notice: once a day it asks GitHub for the number of the latest version, and shows it at the bottom of the window. It's off by default.

## Where things are

| What | Where |
|---|---|
| Settings | `~/.config/quack/config.toml` |
| Index and undo history | `~/.local/share/quack/` |
| Thumbnails | `~/.cache/thumbnails/`, shared with the other apps |

## Build from source

You need Rust 1.96 or newer and the GStreamer and zstd headers.

```sh
# Ubuntu, Debian
sudo apt install build-essential pkg-config python3 libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libzstd-dev
# Fedora
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config python3 gstreamer1-devel gstreamer1-plugins-base-devel libzstd-devel

git clone https://github.com/pedronalis/quack-fm
cd quack-fm
cargo build --release
./install.sh
```

`scripts/check.sh` runs clippy and the tests, about 800 of them, without opening a window.

| Crate | What's in it |
|---|---|
| `qk-core` | Listing, copying, trash, tags, settings and archives, with no interface code |
| `qk-index` | The SQLite index and the watcher that keeps it current |
| `qk-media` | Video, audio and thumbnails |
| `qk-ui` | The egui widgets. They return what the user asked for and never touch the disk |
| `qk-app` | The window, the worker threads, undo and the D-Bus services |

Listing, copying, searching and thumbnails run on worker threads. The interface thread only draws, so a slow disk doesn't freeze the window.

## Support

Quack is free and open-source software built independently. If it saves you time, you can support development on [Ko-fi](https://ko-fi.com/pedronalis).

## License and contributing

Quack is licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE), `GPL-3.0-or-later`), Copyright (c) 2026 Pedro Guina Saltareli. Bug reports and pull requests are covered in [CONTRIBUTING.md](CONTRIBUTING.md). For a security problem, see [SECURITY.md](SECURITY.md).

The interface font is [Geist](https://github.com/vercel/geist-font), under the SIL Open Font License. The paintings and prints in the screenshots are public-domain works from the [Cleveland Museum of Art](https://www.clevelandart.org/open-access). Finder and Quick Look are Apple's names, and the logos of languages and consoles used as file icons belong to their owners. Quack isn't affiliated with any of them.

## AI-assisted development

Most of Quack's Rust code and tests were written with AI coding agents. I decide what gets built, test it and use it every day as my own file manager.
