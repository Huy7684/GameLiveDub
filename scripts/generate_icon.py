"""Build crisp squircle icon.png and multi-resolution icon.ico for AutoDich."""

from __future__ import annotations

from pathlib import Path
from PIL import Image, ImageDraw, ImageFont


def make_squircle_icon(src: Image.Image, size: int = 512) -> Image.Image:
    """Apply an anti-aliased rounded-square (squircle) mask and subtle glass edge."""
    w, h = src.size
    # Gentle 10% center zoom so the subject fills Windows taskbar sizes cleanly
    inset = int(min(w, h) * 0.10)
    cropped = src.crop((inset, inset, w - inset, h - inset))
    img = cropped.convert("RGBA").resize((size, size), Image.Resampling.LANCZOS)

    scale = 4
    hi = size * scale
    mask = Image.new("L", (hi, hi), 0)
    mdraw = ImageDraw.Draw(mask)
    pad = 6 * scale
    radius = int(size * 0.225) * scale
    mdraw.rounded_rectangle([pad, pad, hi - pad, hi - pad], radius=radius, fill=255)
    mask = mask.resize((size, size), Image.Resampling.LANCZOS)

    out = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    out.paste(img, (0, 0), mask)

    # Subtle glass hairline rim
    overlay = Image.new("RGBA", (hi, hi), (0, 0, 0, 0))
    odraw = ImageDraw.Draw(overlay)
    odraw.rounded_rectangle(
        [pad, pad, hi - pad, hi - pad],
        radius=radius,
        outline=(255, 255, 255, 42),
        width=2 * scale,
    )
    overlay = overlay.resize((size, size), Image.Resampling.LANCZOS)
    return Image.alpha_composite(out, overlay)


def generate_fallback_source(size: int = 512) -> Image.Image:
    img = Image.new("RGBA", (size, size), (17, 19, 29, 255))
    draw = ImageDraw.Draw(img)
    draw.ellipse([96, 96, size - 96, size - 96], outline=(244, 114, 182, 200), width=10)
    try:
        font = ImageFont.truetype("segoeui.ttf", 180)
    except OSError:
        font = ImageFont.load_default()
    draw.text((size // 2 - 60, size // 2 - 105), "A", fill=(251, 207, 232, 255), font=font)
    return img


def generate_icon(output_dir: Path) -> tuple[Path, Path]:
    output_dir.mkdir(parents=True, exist_ok=True)
    source_path = output_dir / "icon_source.png"
    png_path = output_dir / "icon.png"
    ico_path = output_dir / "icon.ico"

    if source_path.exists():
        with Image.open(source_path) as src:
            final_img = make_squircle_icon(src, size=512)
    elif png_path.exists() and ico_path.exists():
        return ico_path, png_path
    else:
        final_img = make_squircle_icon(generate_fallback_source(512), size=512)

    final_img.save(png_path, format="PNG")
    final_img.save(
        ico_path,
        format="ICO",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    return ico_path, png_path


if __name__ == "__main__":
    root = Path(__file__).resolve().parent.parent
    ico, png = generate_icon(root / "assets")
    print(f"Generated {ico} and {png}")
