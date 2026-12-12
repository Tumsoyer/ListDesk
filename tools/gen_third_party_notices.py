#!/usr/bin/env python3
"""按实际链接进二进制的依赖重新生成 THIRD-PARTY-NOTICES.md。

用法（仓库根）：python tools/gen_third_party_notices.py

数据来源：
- `cargo tree` 取正常依赖（不含构建期依赖里未链接的部分不区分，统一按元数据许可证列出）；
- `cargo metadata` 读每个组件的 license 与仓库来源；
- 本地 registry 里的 LICENSE / NOTICE 取版权行与许可全文。

输出只保留需要随二进制分发的组件清单与宽松许可全文，缺项直接报错，避免静默漏项。
"""

import glob
import json
import os
import re
import shutil
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "THIRD-PARTY-NOTICES.md")
TARGET = "x86_64-pc-windows-msvc"
LICENSE_RE = re.compile(r"(LICEN[CS]E|COPYING|UNLICENSE)", re.I)


def run(cmd):
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    if proc.returncode != 0:
        sys.exit(f"命令失败: {' '.join(cmd)}\n{proc.stderr.strip()}")
    return proc.stdout


def linked_crates():
    """cargo tree 里出现在二进制依赖链路中的 crate 名字集合。"""
    tree = run(["cargo", "tree", "--offline", "--target", TARGET, "-e", "normal", "--prefix", "none"])
    names = set()
    for line in tree.splitlines():
        line = re.sub(r" \(\*\)$", "", line.strip())
        if not line:
            continue
        name = line.split(" v")[0].split(" ")[0]
        if name and name != "listdesk":
            names.add(name)
    return names


def registry_dirs():
    cargo_home = os.environ.get("CARGO_HOME") or os.path.expanduser("~/.cargo")
    return glob.glob(os.path.join(cargo_home, "registry", "src", "*"))


def find_dir(name, version, roots):
    for root in roots:
        path = os.path.join(root, f"{name}-{version}")
        if os.path.isdir(path):
            return path
    return None


def license_files(path):
    if not path:
        return []
    return sorted(
        f
        for f in os.listdir(path)
        if LICENSE_RE.match(f) and os.path.isfile(os.path.join(path, f))
    )


def copyright_line(crate, path):
    notices = []
    licences = license_files(path)
    if path:
        notices = [f for f in os.listdir(path) if f.upper().startswith("NOTICE")]
    for name in notices:
        for line in open(os.path.join(path, name), encoding="utf-8", errors="ignore"):
            line = line.strip()
            if re.match(r"(Copyright|\(c\)|©)", line, re.I) and len(line) < 200:
                return line
    for name in [f for f in licences if "APACHE" not in f.upper()] or licences:
        lines = [
            l.strip()
            for l in open(os.path.join(path, name), encoding="utf-8", errors="ignore").read().split("\n")
            if l.strip()
        ]
        if not lines:
            continue
        for index, line in enumerate(lines[:8]):
            if "COPYRIGHT AND PERMISSION NOTICE" in line.upper():
                following = [x for x in lines[index + 1 : index + 4] if x]
                if following:
                    return following[0]
        for line in lines:
            if re.match(r"(Copyright|\(c\)|©)", line, re.I) and len(line) < 200:
                if re.search(r"copyright (notice|owner|holder|law|license|statement)", line, re.I):
                    continue
                # Apache-2.0 正文里的 "(c) You must retain…"、"Licensor" 是条款原文，不是版权行。
                if re.search(r"(you must retain|licensor|derivative works|permission notice)", line, re.I):
                    continue
                if "PERMISSION NOTICE" in line.upper():
                    continue
                return line
        head = lines[0]
        if len(head) < 200 and not re.match(
            r"(MIT License|Apache|UNICODE|The MIT|Permission|Redistribution|Boost)", head, re.I
        ):
            return head
    authors = ", ".join(crate.get("authors") or [])
    if authors:
        return authors
    repository = crate.get("repository") or "上游仓库"
    return f"上游未提供版权行（{repository}）"


def license_text(path, want):
    for name in license_files(path):
        if name.upper() == want.upper():
            return open(os.path.join(path, name), encoding="utf-8", errors="ignore").read()
    return ""


def strip_copyright(text):
    return "\n".join(
        line for line in text.split("\n") if not re.match(r"\s*copyright", line, re.I)
    ).strip()


def section(title, body, note=None):
    parts = [f"\n## {title} 全文\n"]
    if note:
        parts.append(note + "\n")
    parts.append("```text\n" + body.strip() + "\n```")
    return "\n".join(parts)


def main():
    metadata = json.loads(
        run(
            [
                "cargo",
                "metadata",
                "--offline",
                "--filter-platform",
                TARGET,
                "--format-version",
                "1",
            ]
        )
    )
    linked = linked_crates()
    roots = registry_dirs()
    crates = [
        p
        for p in metadata["packages"]
        if p["name"] in linked and p["name"] != "listdesk" and p.get("source")
    ]
    crates.sort(key=lambda p: (p["name"].lower(), p["version"]))

    rows = []
    by_key = {}
    for crate in crates:
        path = find_dir(crate["name"], crate["version"], roots)
        if path is None:
            sys.exit(f"找不到本地源码目录: {crate['name']} {crate['version']}")
        licence = crate.get("license") or "?"
        by_key[(crate["name"], crate["version"])] = (crate, path)
        rows.append((crate["name"], crate["version"], licence, copyright_line(crate, path)))

    parts = [
        "# 第三方组件声明\n",
        "ListDesk 以二进制形式链接下列开源组件。本文件列出组件、版本、许可证与版权归属，"
        "并在文末附上各组件的许可全文。分发 `ListDesk.exe` 时随附本文件与 `LICENSE`。\n",
        "Apache-2.0 的条款见下文，CPUI 的商标说明见 `CPUI-NOTICE`；"
        "本项目不修改任何上游源码，只以编译产物参与分发。\n",
        "本文件由 `tools/gen_third_party_notices.py` 生成，依赖变动后重新运行。\n",
        "## 组件清单\n",
    ]
    for name, version, licence, owner in rows:
        parts.append(f"- `{name}` {version} — {licence} — {owner}")

    mit = by_key.get(("tracing", "0.1.44")) or next(
        (v for k, v in by_key.items() if "MIT" in (v[0].get("license") or "")), None
    )
    if mit is None:
        sys.exit("没有可用的 MIT 许可全文来源")
    mit_text = None
    for name in license_files(mit[1]):
        text = open(os.path.join(mit[1], name), encoding="utf-8", errors="ignore").read()
        if "Permission is hereby granted" in text:
            mit_text = text
            break
    if mit_text is None:
        sys.exit("MIT 许可全文读取失败")
    parts.append(section("MIT License", strip_copyright(mit_text), note="各组件的版权行见上方清单。"))

    apache_crate = by_key.get(("cpui", "0.1.4")) or next(
        (v for k, v in by_key.items() if "Apache-2.0" in (v[0].get("license") or "")), None
    )
    if apache_crate is None:
        sys.exit("没有可用的 Apache-2.0 许可全文来源")
    apache_text = license_text(apache_crate[1], "LICENSE")
    if "Apache License" not in apache_text or "Version 2.0" not in apache_text:
        sys.exit("Apache-2.0 许可全文读取失败")
    parts.append(
        section(
            "Apache License 2.0",
            apache_text,
            note="CPUI 的版权与商标说明见 `CPUI-NOTICE`；各组件的版权行见上方清单。",
        )
    )

    unicode_crate = by_key.get(("icu_segmenter", "2.4.0"))
    if unicode_crate:
        parts.append(section("Unicode License V3", license_text(unicode_crate[1], "LICENSE")))

    zlib_crate = by_key.get(("foldhash", "0.2.0"))
    if zlib_crate:
        parts.append(
            section(
                "Zlib License",
                strip_copyright(license_text(zlib_crate[1], "LICENSE")),
                note="各组件的版权行见上方清单。",
            )
        )

    bsd0_crate = by_key.get(("adler2", "2.0.1"))
    if bsd0_crate:
        text = ""
        for name in license_files(bsd0_crate[1]):
            if "0BSD" in name.upper():
                text = open(os.path.join(bsd0_crate[1], name), encoding="utf-8", errors="ignore").read()
        if text:
            parts.append(section("0BSD License", strip_copyright(text)))

    # dpi 内嵌 libm，其中 musl 与 CORE-MATH 的版权行只写在随包的 LICENSE-LIBM-MIT 里。
    dpi_crate = by_key.get(("dpi", "0.1.2"))
    if dpi_crate:
        libm = license_text(dpi_crate[1], "LICENSE-LIBM-MIT")
        if not libm:
            sys.exit("dpi 的 LICENSE-LIBM-MIT 读取失败")
        parts.append(section("libm（dpi）附带声明", libm))

    parts.append(
        "\n## 说明\n\n"
        "- 上表只包含链接进 `ListDesk.exe` 的组件；构建期工具（如 `embed-resource`）与仅其他平台使用的依赖不参与分发。\n"
        "- `windows` / `windows-sys` 是微软官方发布的 Win32 绑定，按 MIT OR Apache-2.0 使用。\n"
        "- `harfrust` 的代码为 MIT，数据文件按 Unicode License V3 发布，全文见下文。\n"
        "- CPUI 0.1.4（含 `cpui-icons`、`cpui-render`）为 Apache-2.0，版权见上方清单，NOTICE 见 `CPUI-NOTICE`。\n"
    )

    text = "\n".join(parts)
    if not text.endswith("\n"):
        text += "\n"
    with open(OUT, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)
    print(f"写入 {os.path.relpath(OUT, ROOT)}：{len(rows)} 个组件")


if __name__ == "__main__":
    main()
