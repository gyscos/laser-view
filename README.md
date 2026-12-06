# laser-svg-thumbnailer

Thumbnails of laser cutting files: a tilted 3D view of the parts cut from the sheet, with their
engraves and scores.

![Thumbnail of examples/panel.laser.svg](docs/examples.png)

Files named `*.laser.svg` get their own MIME type, `image/x-laser-svg`, a subclass of
`image/svg+xml`, so SVG editors still open them while file managers that follow the freedesktop
thumbnailer spec (GNOME Files, Nemo, Caja, ...) use this thumbnailer instead of the plain SVG one.

## Colours

Each colour is a separate step in the laser software (built for the Glowforge, but nothing here is
specific to it):

| Colour | Drawn as | Operation |
|---|---|---|
| `#ff0000` red | stroke, no fill | cut: holes and inner cutouts |
| `#00a000` green | stroke, no fill | cut: part outlines, set to run last |
| `#0000ff` blue | stroke, no fill | score |
| `#000000` black | fill, no stroke | engrave |
| `#b0b0b0` light grey | stroke | reference, such as the board frame: not drawn |

Any other stroke colour is drawn as a cut, and any fill other than white as an engrave. The parts
are the even-odd interior of the closed cuts; cuts that do not close (living hinges) are drawn as
slits. A file without closed cuts is drawn as a plain board around its marks.

## Sheet thickness

In order:

1. a `data-laser-thickness` attribute on the root `<svg>`, in millimetres:
   `<svg ... data-laser-thickness="5.1">`;
2. a size at the end of the file name: `drawer 5.4mm.laser.svg`, `shelf_0.125in.laser.svg`;
3. 3 mm.

Walls are drawn at least 3 pixels high, so thin sheets still read as 3D in small thumbnails.

## Usage

```sh
laser-svg-thumbnailer --size 256 part.laser.svg part.png
```

## Installing

```sh
cargo build --release
install -Dm755 target/release/laser-svg-thumbnailer /usr/bin/laser-svg-thumbnailer
install -Dm644 data/laser-svg.xml /usr/share/mime/packages/laser-svg.xml
install -Dm644 data/laser-svg.thumbnailer /usr/share/thumbnailers/laser-svg.thumbnailer
update-mime-database /usr/share/mime
```

Thumbnails made before installing are cached: delete them from `~/.cache/thumbnails` to see the new
ones.
