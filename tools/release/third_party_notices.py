#!/usr/bin/env python3
"""Write THIRD_PARTY_NOTICES.md for native code in rozi release archives.

Rust crates are listed by `cargo deny`; this file covers what they cannot see. The source of truth
is the `THIRD_PARTY.md` table shipped in the locked `tui-lipan-ghostty-vt-src` crate. Only rows
used `linked` end up in the binary; `build` rows run only while compiling. Theme palette
attributions are prepended from this script. Zig's own runtime
(`compiler_rt` and the parts of its standard library that libghostty-vt uses) is compiled into the
same static library and is added here, alongside the notice for Windows ConPTY.

    python3 tools/release/third_party_notices.py          # rewrite THIRD_PARTY_NOTICES.md
    python3 tools/release/third_party_notices.py --check  # fail if it is out of date
"""

import argparse
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "THIRD_PARTY_NOTICES.md"
SOURCE_CRATE = "tui-lipan-ghostty-vt-src"

ZIG_LICENSE = """The MIT License (Expat)

Copyright (c) Zig contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
"""


# Microsoft Terminal LICENSE, as published by Microsoft for the MIT-licensed NuGet package.
CONPTY_LICENSE = """Copyright (c) Microsoft Corporation. All rights reserved.

MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
"""

# Palette attributions. They are not in the Ghostty table, and release archives ship this file, so
# the generator owns them. A hand edit here would fail `--check`.
THEME_PRESETS = """# Theme presets

## Flexoki

Palette adapted from [Flexoki](https://github.com/kepano/flexoki).

```text
MIT License

Copyright (c) 2023 Steph Ango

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
```

## Everforest

Palette adapted from [Everforest](https://github.com/sainnhe/everforest).

```text
MIT License

Copyright (c) 2019 sainnhe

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
```

"""


def source_crate() -> tuple[str, Path]:
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--locked", "--format-version", "1", "--features", "ghostty-engine"], cwd=ROOT
        )
    )
    for package in metadata["packages"]:
        if package["name"] == SOURCE_CRATE:
            return package["version"], Path(package["manifest_path"]).parent
    sys.exit(f"{SOURCE_CRATE} is not in Cargo.lock")


def linked_rows(table: str) -> list[list[str]]:
    rows = []
    for line in table.splitlines():
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if len(cells) == 5 and cells[3] == "linked":
            rows.append(cells)
    if not rows:
        sys.exit("THIRD_PARTY.md lists no linked code; has its format changed?")
    return rows


def render() -> str:
    version, crate = source_crate()
    rows = linked_rows((crate / "THIRD_PARTY.md").read_text(encoding="utf-8"))
    out = [
        "# Third-party notices",
        "",
        "rozi is MPL-2.0 (see `LICENSE`). Builds with the Ghostty terminal engine,",
        "which include the release archives, also contain the native code below, compiled from",
        f"`{SOURCE_CRATE}` {version}.",
        "",
        "Generated by `tools/release/third_party_notices.py`; do not edit by hand.",
        "",
        "| Project | Version | Licence |",
        "| --- | --- | --- |",
    ]
    out += [f"| {name} | {release} | {licence} |" for name, release, licence, _, _ in rows]
    out.append("| Zig runtime (`compiler_rt`, standard library) | 0.17 | MIT |")
    out.append("| Microsoft ConPTY and OpenConsole (Windows) | 1.25.261109001 | MIT |")
    for name, release, licence, _, files in rows:
        out += ["", f"## {name} {release}", "", f"Licence: {licence}."]
        for file in files.split("<br>"):
            path = file.strip().strip("`")
            text = (crate / path).read_text(encoding="utf-8").strip("\n")
            out += ["", f"`{Path(path).name}`:", "", "```text", text, "```"]
    out += ["", "## Zig runtime 0.17", "", "Licence: MIT.", "", "```text", ZIG_LICENSE.strip("\n"), "```"]
    out += [
        "", "## Microsoft ConPTY and OpenConsole", "", "Licence: MIT.", "",
        "```text", CONPTY_LICENSE.strip("\n"), "```",
    ]
    return THEME_PRESETS + "\n".join(out) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if the file is out of date")
    args = parser.parse_args()
    text = render()
    if args.check:
        current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
        if current != text:
            sys.exit(f"{OUTPUT.name} is out of date; run python3 tools/release/third_party_notices.py")
        return
    OUTPUT.write_text(text, encoding="utf-8")


if __name__ == "__main__":
    main()
