# laser-view

Previews of laser cutting files: a tilted 3D view of the parts cut from the sheet, with their
engraves and scores. It renders PNG images of any size, and doubles as a file manager thumbnailer.

![Thumbnail of examples/panel.laser.svg](docs/examples.png)

Files named `*.laser.svg` get their own MIME type, `image/x-laser-svg`, a subclass of
`image/svg+xml`, so SVG editors still open them while file managers that follow the freedesktop
thumbnailer spec (GNOME Files, Nemo, Caja, ...) use this thumbnailer instead of the plain SVG one.

## Colours

Each colour is a separate step in the laser software. By default (built for the Glowforge, but
nothing here is specific to it):

| Colour | Drawn as | Operation |
|---|---|---|
| `#ff0000` red | stroke, no fill | cut: holes and inner cutouts |
| `#00a000` green | stroke, no fill | cut: part outlines, set to run last |
| `#0000ff` blue | stroke, no fill | score |
| `#000000` black | fill, no stroke | engrave |
| `#b0b0b0` light grey | stroke | ignored: board frame, notes |
| `#ffffff` white | fill | ignored: page background |

Strokes in any other colour are drawn as cuts, and fills in any other colour as engraves.

The cuts are joined into one graph: ends closer than 0.1 mm meet, and cuts are split where they
cross or where one ends on another, so outlines can be written in one path, as separate segments
(as many DXF conversions do), with duplicates, or with edges shared by neighbouring parts.

Material changes across closed cuts, each counted once however often it is drawn. Open cuts that
meet end to end, two at a time, count as one closed cut, so a hole written as separate lines stays
a hole. Material also changes around what open cuts outline: the regions reached from outside
across open cuts, such as an outline written as lines, a neighbour drawn as three lines beside a
closed part, or a tab added as lines. An edge on two of these does not change it, as in the
even-odd rule: a rectangle drawn on the edge of an outline is a notch, and two overlapping closed
shapes leave a hole where they overlap. Other open cuts divide the material into pieces without
changing it, like the lines of a jigsaw puzzle; those that enclose nothing (living hinges) are
slits.

Pieces drawn as lines and the holes in them can look alike. A closed cut within such a piece, or
one a line between two pieces runs through (a finger notch), is a hole; a closed cut among several
pieces drawn as lines is a part. When a drawing stays ambiguous, it is drawn with the material:
a hole on the line between two pieces where that line stops at the hole, or a hole made of open
lines that do not close on their own (a slit meeting it at a corner, a circle split into arcs
where a slit meets it, half-arcs left by removing overlaps), is drawn as a piece. Closed cuts
inside a closed cut are holes, so a closed frame drawn around closed squares (an inlay) shows the
squares as holes.

When a score, slit or engrave lies entirely outside every part (calibration and test files,
labels on the offcut), or nothing is cut out, the sheet is drawn as a plain board around all the
marks, with the cuts as lines on it.

Text and images are left out, as laser software such as the Glowforge's only cuts paths: convert
text to paths to cut, score or engrave it.

## Configuration

The colours of each operation are set in a TOML file. Print the defaults as a template:

```sh
laser-view --print-default-config > config.toml
```

A file only needs the keys it changes; the others keep their default. For example, to also score
grey strokes and ignore strokes in colours not listed:

```toml
[stroke]
score = ["#0000ff", "#808080"]
other = "ignore"
```

A colour listed under one operation leaves the default lists of the others, so this moves blue
from score to cut:

```toml
[stroke]
cut = ["#ff0000", "#00a000", "#0000ff"]
```

The file given with `--config` is used, or else `$XDG_CONFIG_HOME/laser-view/config.toml`
(`~/.config/...`) if it exists. A configuration error (unknown key, invalid colour, a colour
listed under two operations) makes every thumbnail fail with a message on stderr, rather than
drawing with colours you did not mean.

## Preview colours

The sheet is drawn as plywood by default. Options set each colour, written `#rrggbb` or `#rgb`:

| Option | Default | Colour of |
|---|---|---|
| `--material-colour` | `#dcb68a` | the sheet |
| `--edge-colour` | `#6a452a` | the cut edges (charred on wood) |
| `--engrave-colour` | `#7a5233` | the engraves |
| `--score-colour` | `#4a2f1c` | the scores |
| `--slit-colour` | `#2e1d12` | the cuts that leave no hole (slits, living hinges), and the cuts on a board |

For black acrylic, with frosted engraves and scores and no burn marks:

```sh
laser-view --material-colour '#222226' --edge-colour '#4a4a52' --engrave-colour '#b8b8bc' \
  --score-colour '#8a8a90' --slit-colour '#9a9aa0' part.laser.svg part.png
```

A file can set its own colours with attributes on its root `<svg>`, named after the options:
`data-laser-material-colour`, `data-laser-edge-colour`, `data-laser-engrave-colour`,
`data-laser-score-colour` and `data-laser-slit-colour`. They take precedence over the options; the
colours a file leaves out come from the options, so a file that should look the same everywhere
sets all five:

```svg
<svg ... data-laser-thickness="3" data-laser-material-colour="#c8202a"
  data-laser-edge-colour="#e8505a" data-laser-engrave-colour="#f2c4c6"
  data-laser-score-colour="#eaa0a4" data-laser-slit-colour="#701015">
```

A value that is not a colour, or a `data-laser-` attribute that is none of these nor
`data-laser-thickness` (such as `data-laser-material-color`), is an error.

## Customizing the thumbnails

File managers run the command of a `.thumbnailer` file, so thumbnail options go on its `Exec`
line. `laser-view --install` writes one for the current user in `~/.local/share/thumbnailers`,
which takes precedence over the system one and survives upgrades, running laser-view with the
`--config` and colour options given along:

```sh
laser-view --install --material-colour '#222226' --edge-colour '#4a4a52' \
  --config /usr/local/etc/laser-view/config.toml
```

Run it again to change them; `laser-view --uninstall` goes back to the system thumbnailer.
`laser-view --install --system` takes the same options, for all users.

GNOME runs thumbnailers in a sandbox that only shows them `/usr`, so the entry must run a binary
under `/usr`: once a system binary is installed, run that one
(`/usr/local/bin/laser-view --install ...`) rather than a copy in `~/.cargo/bin`, which
`--install` refuses. The sandbox also hides `~/.config/laser-view/config.toml`: for GNOME Files,
put the configuration file under `/usr`, such as `/usr/local/etc/laser-view/config.toml`, and give
it with `--config`.

When editing a `.thumbnailer` file by hand, quote each option holding `#`, as the desktop entry
format asks: unquoted, a colour given as a separate word (`--material-colour #222226`) starts a
comment that drops the rest of the line.

Thumbnails are cached: delete them from `~/.cache/thumbnails` to see the new ones.

## Sheet thickness

In order:

1. a `data-laser-thickness` attribute on the root `<svg>`, in millimetres:
   `<svg ... data-laser-thickness="5.1">`. A value that is not a number above 0 and up to 100 is
   an error;
2. a size of at most 25 mm right before the extension: `drawer 5.4mm.laser.svg`,
   `shelf_0.125in.laser.svg`;
3. 3 mm.

GNOME Files shows thumbnailers the file under another name, so its thumbnails only see
the attribute.

Walls are drawn at least 3 pixels high, so thin sheets still read as 3D in small thumbnails.

## Usage

```sh
laser-view --size 2048 part.laser.svg part.png
```

`--size` is the length of the larger side of the image, in pixels, up to 8192. Files are refused
with an error when they are over 16 MiB, have more than 200,000 points, have coordinates more than
about 260 m from the origin, have cuts crossing into more than 300,000 vertices, or would take
more than a few seconds to join or draw.

## Installing

```sh
cargo install --git https://github.com/gyscos/laser-view
laser-view --install --system
```

`--install --system` copies the binary to `/usr/local/bin` and installs the `image/x-laser-svg`
type and the thumbnailer under `/usr/local/share`. It runs as root: if needed, through the first of
`sudo`, `doas` and `run0` it finds (or the command given with `--sudo`), printing the command
first. GNOME Files needs it, as its thumbnailer sandbox only sees `/usr`. Other file managers
(Nemo, Caja, Thunar) also work with `laser-view --install`, for the current user, without root.

`cargo install` does not update the copy in `/usr/local/bin`: after upgrading, run
`~/.cargo/bin/laser-view --install --system` again (the new binary, whatever comes first on the
`PATH`). `laser-view --uninstall --system` removes it all, and is needed before installing a
distribution package, which the copy would shadow. Where a package
installs `/usr/bin/laser-view`, `--install --system` refuses to shadow it.

Packages install the same files under `/usr`:

```sh
cargo build --release
install -Dm755 target/release/laser-view /usr/bin/laser-view
install -Dm644 data/laser-svg.xml /usr/share/mime/packages/laser-svg.xml
install -Dm644 data/laser-view.thumbnailer /usr/share/thumbnailers/laser-view.thumbnailer
install -Dm644 data/config.toml /usr/share/doc/laser-view/config.toml
update-mime-database /usr/share/mime
```

Thumbnails made before installing are cached: delete them from `~/.cache/thumbnails` to see the new
ones.
