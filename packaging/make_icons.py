"""アイコン(タイムラインのレイヤー + 再生ボタン)を各サイズの PNG で作る。

使い方: python3 packaging/make_icons.py  → packaging/icons/ubuntutl-<サイズ>.png
"""
import os
from PIL import Image, ImageDraw

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "icons")
S = 1024  # 下書きの大きさ(縮小してなめらかにする)


def draw():
    im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    # 背景: 角の丸い四角(深い紫 → オレンジは Ubuntu 風の配色)
    d.rounded_rectangle((40, 40, S - 40, S - 40), radius=200, fill=(44, 0, 30, 255))
    d.rounded_rectangle((40, 40, S - 40, S - 40), radius=200, outline=(233, 84, 32, 255), width=28)
    # タイムラインのレイヤー(ずれた 3 本の帯)
    bars = [
        (150, 230, 640, (233, 84, 32)),
        (300, 430, 860, (190, 90, 150)),
        (190, 630, 720, (245, 180, 60)),
    ]
    for x0, y, x1, c in bars:
        d.rounded_rectangle((x0, y, x1, y + 130), radius=40, fill=c + (255,))
    # 再生位置の縦線
    d.rounded_rectangle((560, 160, 596, 850), radius=18, fill=(255, 255, 255, 255))
    # 再生ボタン(右下)
    cx, cy, r = 760, 760, 170
    d.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(255, 255, 255, 255))
    d.polygon([(cx - 55, cy - 95), (cx - 55, cy + 95), (cx + 100, cy)], fill=(44, 0, 30, 255))
    return im


def main():
    os.makedirs(OUT, exist_ok=True)
    big = draw()
    for size in (16, 32, 48, 64, 128, 256, 512):
        big.resize((size, size), Image.LANCZOS).save(os.path.join(OUT, f"ubuntutl-{size}.png"), optimize=True)


if __name__ == "__main__":
    main()
