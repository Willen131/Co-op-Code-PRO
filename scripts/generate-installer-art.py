from pathlib import Path

from PIL import Image, ImageDraw

assets = Path(__file__).resolve().parents[1] / "assets"
with Image.open(assets / "prod" / "coop-code-windows.ico") as source:
    logo = source.convert("RGBA")

for name, size, width, center in [
    ("sidebar", (164, 314), 100, (82, 130)),
    ("header", (150, 57), 48, (118, 29)),
]:
    canvas = Image.new("RGB", size, "#16191c")
    draw = ImageDraw.Draw(canvas)
    for radius in (width, width * 3 // 2, width * 2):
        x, y = center
        draw.ellipse((x-radius, y-radius, x+radius, y+radius), outline="#33383c")
    mark = logo.resize((width, width), Image.Resampling.LANCZOS)
    canvas.paste(mark, (center[0]-width//2, center[1]-width//2), mark)
    canvas.save(assets / f"installer-{name}.bmp")
