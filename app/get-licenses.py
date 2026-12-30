"""收集編進執行檔的 Rust 套件授權條文，放到 app/vendor/licenses 供打包。用法：python app/get-licenses.py [輸出資料夾] [目標平台]"""
import json
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
CODE = {".rs", ".c", ".h", ".go", ".py", ".pl", ".html"}
TARGET = "x86_64-pc-windows-msvc"
NAME = re.compile(r"(?i)^(licen[sc]e|copying|copyright|notice|unlicense)")
MIT = (HERE / "licenses/rust/MIT.txt").read_text("utf-8")
BSD3 = (HERE / "licenses/rust/BSD-3-Clause.txt").read_text("utf-8")
OBJC = MIT.format("Copyright (c) Mads Marquart")
WEBVIEW = "Copyright (c) 2021 Bill Avery"
# 發行的套件裡漏放條文的，用原始碼庫裡的版權聲明補上；MPL 的條文在同一份檔案的其他套件裡
MISSING = {
    "qrcodegen": MIT.format("Copyright (c) Project Nayuki"),
    "webview2-com": MIT.format(WEBVIEW),
    "webview2-com-macros": MIT.format(WEBVIEW),
    "webview2-com-sys": MIT.format(WEBVIEW),
    # 只有 Mac 版用到。作者照套件自己的資料寫，原始碼庫是 https://github.com/madsmtm/objc2
    **dict.fromkeys(["block2", "dispatch2", "objc2", "objc2-app-kit", "objc2-core-foundation", "objc2-core-graphics", "objc2-encode", "objc2-exception-helper",
                     "objc2-foundation", "objc2-io-surface", "objc2-media-player", "objc2-osa-kit", "objc2-quartz-core", "objc2-web-kit"], OBJC),
    "alloc-stdlib": BSD3.format("Copyright (c) 2016 Dropbox, Inc."),
    "selectors": "Mozilla Public License 2.0\nhttps://mozilla.org/MPL/2.0/\n",
}
# 不是套件，但也連結在執行檔裡
EXTRA = {
    "Rust 標準程式庫　https://github.com/rust-lang/rust": MIT.format("Copyright (c) The Rust Project Contributors"),
    "Microsoft WebView2 Loader　https://aka.ms/webview": BSD3.format("Copyright (C) Microsoft Corporation. All rights reserved."),
}


def packages(meta):
    """rondo 正式版會用到的套件，不含只在編譯時用的。"""
    all_ = {p["id"]: p for p in meta["packages"]}
    deps = {n["id"]: [d["pkg"] for d in n["deps"] if any(k["kind"] is None for k in d["dep_kinds"])] for n in meta["resolve"]["nodes"]}
    todo, seen = [i for i, p in all_.items() if p["name"] == "rondo"], set()
    while todo:
        if (i := todo.pop()) not in seen:
            seen.add(i)
            todo += deps[i]
    return sorted((all_[i] for i in seen if all_[i]["source"]), key=lambda p: (p["name"], p["version"]))


def texts(p):
    root = Path(p["manifest_path"]).parent
    files = {f for f in root.rglob("*") if NAME.match(f.name) and f.suffix.lower() not in CODE}
    if p["license_file"]:
        files.add(root / p["license_file"])
    found = [f.read_text("utf-8", "replace").strip() for f in sorted(files) if f.is_file()]
    if not found and p["name"] in MISSING:
        found = [MISSING[p["name"]].strip()]
    if not found:
        raise SystemExit(f"{p['name']} {p['version']} 沒有附授權條文，請查明後加進 MISSING")
    return found


def collect(meta):
    """條文相同的合併，列出適用的套件。"""
    groups, known = {}, {}
    entries = [(f"{p['name']} {p['version']}（{p['license'] or '見條文'}）　{p['repository'] or 'https://crates.io/crates/' + p['name']}", texts(p)) for p in packages(meta)]
    for name, found in entries + [(k, [v.strip()]) for k, v in EXTRA.items()]:
        for t in found:
            key = known.setdefault("".join(t.split()), t)
            groups.setdefault(key, []).append(name)
    line = "=" * 80
    head = "Rondo 使用的開放原始碼套件與授權條文\n每個套件的原始碼都在列出的網址，或 https://crates.io 的同名同版本頁面。Rondo 沒有修改它們。\nmpv 的授權在 mpv 資料夾。\n"
    return head + "".join(f"\n{line}\n" + "\n".join(dict.fromkeys(n)) + f"\n{line}\n\n{t}\n" for t, n in groups.items())


def main(out, target=TARGET):
    if "windows" not in target:
        EXTRA.pop("Microsoft WebView2 Loader　https://aka.ms/webview", None)
    r = subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target],
                       cwd=HERE, capture_output=True, encoding="utf-8")
    if r.returncode:
        raise SystemExit(r.stderr)
    out.mkdir(parents=True, exist_ok=True)
    (out / "THIRD-PARTY.txt").write_text(collect(json.loads(r.stdout)), "utf-8-sig", newline="\r\n")


if __name__ == "__main__":
    main(Path(sys.argv[1]) if len(sys.argv) > 1 else HERE / "vendor/licenses", *sys.argv[2:3])
