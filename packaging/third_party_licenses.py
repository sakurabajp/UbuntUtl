"""UbuntUtl の本体に組み込まれている他のライブラリの、著作権表示とライセンス文をまとめる。

使い方: python3 packaging/third_party_licenses.py <出力ファイル>

- 対象は `cargo tree` で ubuntutl が実際に使う(Linux 向けの)ライブラリ
- 各ライブラリに入っている LICENSE / COPYING / NOTICE などのファイルをそのまま載せる
- ファイルが入っていないものは、宣言されたライセンスの標準の文面で補う
  (「A OR B」のように選べるものは MIT を選ぶ)
- 同じ文面は 1 回だけ載せ、その文面に当てはまるライブラリを並べる
"""
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LICENSE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|notice|copyright|unlicense)")

MIT_TEMPLATE = """MIT License

Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


def run(args):
    return subprocess.run(args, cwd=ROOT, check=True, capture_output=True, text=True).stdout


def used_packages():
    """ubuntutl が使うライブラリの (名前, 版)"""
    out = run(["cargo", "tree", "-p", "ubuntutl", "-e", "normal", "--prefix", "none", "--format", "{p}"])
    used = set()
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1].startswith("v"):
            used.add((parts[0], parts[1][1:]))
    return used


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read().strip() + "\n"


def license_files(directory):
    files = []
    for name in sorted(os.listdir(directory)):
        path = os.path.join(directory, name)
        if os.path.isfile(path) and LICENSE_FILE.match(name):
            files.append(path)
    return files


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    meta = json.loads(run(["cargo", "metadata", "--format-version", "1", "--locked"]))
    used = used_packages()
    packages = [p for p in meta["packages"] if p["source"] and (p["name"], p["version"]) in used]
    packages.sort(key=lambda p: (p["name"], p["version"]))

    # 標準の文面の見本(他のライブラリに入っている Apache-2.0 などの本文)を集める
    reference = {}
    for p in packages:
        for path in license_files(os.path.dirname(p["manifest_path"])):
            text = read(path)
            if "Apache License" in text and "Version 2.0, January 2004" in text and "TERMS AND CONDITIONS" in text:
                reference.setdefault("Apache-2.0", text)
            if "DO WHAT THE FUCK YOU WANT TO PUBLIC LICENSE" in text:
                reference.setdefault("WTFPL", text)

    groups = {}  # 文面 → [ライブラリ]
    missing = []
    for p in packages:
        label = f'{p["name"]} {p["version"]}  ({p["license"] or "ライセンスの記載なし"})'
        directory = os.path.dirname(p["manifest_path"])
        texts = [read(f) for f in license_files(directory)]
        # 組み込みフォント(egui の既定のフォント)のライセンス
        fonts = os.path.join(directory, "fonts")
        if os.path.isdir(fonts):
            texts += [read(os.path.join(fonts, f)) for f in sorted(os.listdir(fonts)) if f.endswith(".txt")]
        if not texts:
            declared = p["license"] or ""
            holders = ", ".join(a.split(" <")[0] for a in p.get("authors") or []) or f'the {p["name"]} authors'
            if "MIT" in declared:
                texts = [MIT_TEMPLATE.format(holders=holders)]
            elif "Apache-2.0" in declared and "Apache-2.0" in reference:
                texts = [f"Copyright (c) {holders}\n\n" + reference["Apache-2.0"]]
            elif "WTFPL" in declared and "WTFPL" in reference:
                texts = [reference["WTFPL"]]
            elif "CC0-1.0" in declared:
                texts = ["CC0 1.0 Universal (Public Domain Dedication)\nhttps://creativecommons.org/publicdomain/zero/1.0/legalcode\n"]
            else:
                missing.append(label)
                continue
        groups.setdefault("\n\n".join(texts), []).append(label)

    with open(sys.argv[1], "w", encoding="utf-8") as out:
        out.write("UbuntUtl に組み込まれているライブラリのライセンス\n")
        out.write("=" * 60 + "\n\n")
        out.write("UbuntUtl 本体は MIT License です(/usr/share/doc/ubuntutl/LICENSE)。\n")
        out.write("以下は、本体に組み込まれている Rust のライブラリと、そのライセンス文です。\n\n")
        out.write("FFmpeg(libavcodec など)・ALSA・Vulkan は本体に含めず、\n")
        out.write("インストール先の Ubuntu のパッケージを使います(それぞれのライセンスは /usr/share/doc/<パッケージ名>/copyright)。\n")
        out.write("Ubuntu の FFmpeg は GPL 版としてビルドされています。\n\n")
        for text, labels in sorted(groups.items(), key=lambda kv: kv[1][0]):
            out.write("-" * 60 + "\n")
            out.write("\n".join(labels) + "\n\n")
            out.write(text + "\n")
    print(f"{len(packages)} 個のライブラリ、{len(groups)} 種類の文面を書きました: {sys.argv[1]}")
    if missing:
        print("ライセンス文が見つからないもの:", *missing, sep="\n  ", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
