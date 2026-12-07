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

The parts are the even-odd interior of the loops the cuts form. Cut ends closer than 0.1 mm
join, so the loops close whatever way the outlines are written: in one path, as separate segments
(as many DXF conversions do), with duplicate segments, or with an edge shared by neighbouring
parts. Cuts that do not enclose anything (living hinges) are drawn as slits.

When a score, slit or engrave lies outside every part (calibration and test files, labels on the
offcut), or nothing is cut out, the sheet is drawn as a plain board around all the marks, with the
cuts as lines on it.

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

The first of these files that exists is used:

1. the file given with `--config`;
2. `$XDG_CONFIG_HOME/laser-view/config.toml` (`~/.config/...`);
3. `/usr/local/etc/laser-view/config.toml`.

GNOME runs thumbnailers in a sandbox that hides the home directory and `/etc`, so GNOME Files only
sees the last one. A configuration error (unknown key, invalid colour, a colour listed under two
operations) makes every thumbnail fail with a message on stderr, rather than drawing with colours
you did not mean.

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

`--size` is the length of the larger side of the image, in pixels. Files over 16 MiB, or too
complex to draw in a few seconds, are refused with an error.

## Installing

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
