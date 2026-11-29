"""Draw the original XiaoXin Fan Control app icon. Requires Pillow."""

from math import cos, pi, sin
from pathlib import Path

from PIL import Image, ImageDraw


ART_SIZE = 256
SUPERSAMPLING = 4
CENTER = ART_SIZE // 2
ICON_SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)
CONTAINER = "#D2EDDB"
CONTAINER_EDGE = "#CCE8D6"
FAN = "#1C5944"
HUB = "#A4D5B7"

# The blade curves farther from the hub to evoke a real swept fan.
BLADE = (
    ((130, 122), (125, 106), (128, 79), (148, 65)),
    ((148, 65), (160, 56), (179, 50), (192, 62)),
    ((192, 62), (203, 74), (196, 92), (183, 100)),
    ((183, 100), (169, 109), (147, 106), (142, 129)),
    ((142, 129), (140, 134), (133, 132), (130, 122)),
)


def cubic_points(segment):
    for index in range(17):
        t = index / 16
        rest = 1 - t
        weights = (rest**3, 3 * rest**2 * t, 3 * rest * t**2, t**3)
        yield tuple(
            sum(weight * point[axis] for weight, point in zip(weights, segment))
            for axis in (0, 1)
        )


def rotate(point, angle):
    x, y = (coordinate - CENTER for coordinate in point)
    return (
        CENTER + x * cos(angle) - y * sin(angle),
        CENTER + x * sin(angle) + y * cos(angle),
    )


def scale(point):
    return tuple(round(coordinate * SUPERSAMPLING) for coordinate in point)


def draw_icon():
    image = Image.new("RGBA", (ART_SIZE * SUPERSAMPLING,) * 2)
    draw = ImageDraw.Draw(image)
    draw.rounded_rectangle(
        scale((9, 9, 247, 247)), radius=65 * SUPERSAMPLING, fill=CONTAINER_EDGE
    )
    draw.rounded_rectangle(
        scale((9, 9, 247, 243)), radius=65 * SUPERSAMPLING, fill=CONTAINER
    )
    blade = [point for segment in BLADE for point in cubic_points(segment)]
    for index in range(3):
        angle = index * 2 * pi / 3
        draw.polygon([scale(rotate(point, angle)) for point in blade], fill=FAN)
    draw.ellipse(scale((106, 106, 150, 150)), fill=FAN)
    draw.ellipse(scale((120, 120, 136, 136)), fill=HUB)
    return image.resize((ART_SIZE, ART_SIZE), Image.Resampling.LANCZOS)


def main():
    assets = Path(__file__).resolve().parents[1] / "assets"
    icon = draw_icon()
    # The header draws at 30 logical pixels. Keep the full resolution ICO for Explorer.
    header_icon = icon.resize((64, 64), Image.Resampling.LANCZOS)
    header_icon.save(assets / "fan-app.png", optimize=True)
    (assets / "fan-app.rgba").write_bytes(header_icon.tobytes())
    icon.save(assets / "fan-app.ico", sizes=[(size, size) for size in ICON_SIZES])
    with Image.open(assets / "fan-app.ico") as packed:
        assert packed.ico.sizes() == {(size, size) for size in ICON_SIZES}


if __name__ == "__main__":
    main()
