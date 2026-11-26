#!/usr/bin/env python3
"""Check whether a newer intellij-server build exists than the pinned one.

JetBrains publishes no version listing for
download.jetbrains.com/language-server/intellij-server/ (the directory URL is a
404, every URL under it is per-build, and there is no "latest" alias), so the
newest build has to be read out of the thing that ships it: the VS Code
marketplace wrapper JetBrains.intellij-server, which *is* this product.

  1. The wrapper's version, date and CDN asset URL come from the marketplace
     query API.
  2. The build number and the EULA hash come from the wrapper's own VSIX:
     extension/server/build.txt (e.g. "ILS-271.3588.0") and
     extension/server/EULA.txt -- the file the launcher hashes for --eula.
  3. Both the pinned and the newest distribution URLs are range-probed, so a
     yanked asset shows up, and a bump is proven downloadable *before* you make
     it.

Reading the VSIX: the gallery endpoint serves it gzip-encoded (so ranges would
address gzip bytes, not zip bytes) and the CDN endpoint advertised in the query
response serves the raw zip with Range support. A zip is readable from its
tail -- end-of-central-directory record -> central directory -> one entry's
local header -- so build.txt and EULA.txt cost a few KB of download instead of
the full ~400 MB bundle.

Usage:  python3 scripts/check-server-version.py [--quiet]

Exit:   0 = pin is current
        1 = something newer is published
        2 = check could not be completed (network / parse failure)

Stdlib only, no credentials.
"""
import hashlib
import json
import os
import re
import struct
import sys
import urllib.error
import urllib.request
import zlib

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SERVER_SRC = os.path.join(REPO_ROOT, "src", "language_servers", "intellij_server.rs")

MARKETPLACE_URL = (
    "https://marketplace.visualstudio.com/_apis/public/gallery/extensionquery"
)
MARKETPLACE_BODY = json.dumps(
    {
        "filters": [
            {"criteria": [{"filterType": 7, "value": "JetBrains.intellij-server"}]}
        ],
        # 1 versions + 2 files + 4 categories/tags + 16 version properties +
        # 32 exclude non-validated + 128 asset uri + 256 statistics + 512 latest
        # only. (Do NOT add 1024 unpublished: it moves 'files[].source' off the
        # CDN and onto the 'assetbyname' API, which answers with a full,
        # uncompressed body and no Range support -- a 400 MB download.)
        "flags": 951,
    }
).encode()

ASSET_URL = (
    "https://download.jetbrains.com/language-server/intellij-server/{version}/{name}"
)
ASSETS = [
    ("macos-x64", "intellij-server-{v}.sit"),
    ("macos-arm64", "intellij-server-{v}-aarch64.sit"),
    ("linux-x64", "intellij-server-{v}.tar.gz"),
    ("linux-arm64", "intellij-server-{v}-aarch64.tar.gz"),
    ("windows-x64", "intellij-server-{v}.win.zip"),
]

VSIX_BUILD_ENTRY = "extension/server/build.txt"
VSIX_EULA_ENTRY = "extension/server/EULA.txt"
VSIX_PACKAGE_ASSET = "Microsoft.VisualStudio.Services.VSIXPackage"


def http(url, data=None, headers=None, timeout=30):
    req = urllib.request.Request(url, data=data, headers=headers or {})
    req.add_header("User-Agent", "zed-intellij-version-check")
    return urllib.request.urlopen(req, timeout=timeout)


def http_range(url, start, end, timeout=60):
    """Range-get 'url'. 'end' may be None for "to the end".

    Returns (bytes, total size of the entity).
    """
    req = urllib.request.Request(url)
    req.add_header("User-Agent", "zed-intellij-version-check")
    if start < 0:  # suffix range: the last -start bytes
        wanted = -start
        req.add_header("Range", "bytes=-{}".format(wanted))
    else:
        wanted = None if end is None else end - start + 1
        req.add_header("Range", "bytes={}-{}".format(start, "" if end is None else end))
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        # A host that ignores Range would hand us the whole bundle; cap the read
        # so a missing 206 fails fast instead of pulling ~400 MB.
        body = resp.read(None if wanted else 4096)
        if resp.status != 206 or "/" not in resp.headers.get("Content-Range", ""):
            raise RuntimeError("{} does not honour Range requests".format(url))
        total = int(resp.headers["Content-Range"].rsplit("/", 1)[-1])
    if wanted is not None and len(body) != min(wanted, total):
        raise RuntimeError("short range read from " + url)
    return body, total


_CENTRAL_DIRECTORIES = {}


def zip_entries(url, tail_size=1 << 16):
    """Map entry name -> (method, compressed size, local header offset)."""
    if url in _CENTRAL_DIRECTORIES:
        return _CENTRAL_DIRECTORIES[url]

    tail, total = http_range(url, -tail_size, None)
    eocd = tail.rfind(b"PK\x05\x06")
    if eocd < 0:
        raise RuntimeError(
            "zip end-of-central-directory not in the last {} bytes".format(tail_size)
        )
    cd_size, cd_offset = struct.unpack("<II", tail[eocd + 12 : eocd + 20])
    if 0xFFFFFFFF in (cd_size, cd_offset):
        raise RuntimeError("zip64 central directory is not supported")

    directory, _ = http_range(url, cd_offset, cd_offset + cd_size - 1)
    entries = {}
    pos = 0
    while pos + 46 <= len(directory) and directory[pos : pos + 4] == b"PK\x01\x02":
        (method,) = struct.unpack("<H", directory[pos + 10 : pos + 12])
        (compressed,) = struct.unpack("<I", directory[pos + 20 : pos + 24])
        name_len, extra_len, comment_len = struct.unpack(
            "<HHH", directory[pos + 28 : pos + 34]
        )
        (offset,) = struct.unpack("<I", directory[pos + 42 : pos + 46])
        name = directory[pos + 46 : pos + 46 + name_len].decode("utf-8", "replace")
        entries[name] = (method, compressed, offset)
        pos += 46 + name_len + extra_len + comment_len

    if not entries:
        raise RuntimeError("empty zip central directory")
    _CENTRAL_DIRECTORIES[url] = entries
    return entries


def zip_read(url, name):
    """Read one zip entry over HTTP without downloading the archive."""
    entries = zip_entries(url)
    if name not in entries:
        raise RuntimeError("{} has no {}".format(url, name))
    method, compressed, offset = entries[name]

    header, _ = http_range(url, offset, offset + 29)
    if header[:4] != b"PK\x03\x04":
        raise RuntimeError("bad local header for " + name)
    name_len, extra_len = struct.unpack("<HH", header[26:30])
    data_start = offset + 30 + name_len + extra_len

    payload, _ = http_range(url, data_start, data_start + compressed - 1)
    if method == 0:  # stored
        return payload
    if method == 8:  # deflate, raw
        return zlib.decompress(payload, -15)
    raise RuntimeError("unsupported zip method {} for {}".format(method, name))


def fetch_marketplace():
    """Latest stable wrapper: (version, date, raw-zip URL)."""
    with http(
        MARKETPLACE_URL,
        data=MARKETPLACE_BODY,
        headers={
            "Content-Type": "application/json",
            "Accept": "application/json;api-version=7.2-preview.1",
        },
    ) as resp:
        payload = json.load(resp)
    versions = payload["results"][0]["extensions"][0]["versions"]
    if not versions:
        raise RuntimeError("marketplace returned no versions")
    latest = max(
        (v for v in versions if "pre" not in v["version"].split("-")[-1]),
        key=lambda v: v["lastUpdated"],
    )
    package_url = next(
        (
            f["source"]
            for f in latest.get("files", [])
            if f.get("assetType") == VSIX_PACKAGE_ASSET
        ),
        "",
    )
    return latest["version"], latest["lastUpdated"][:10], package_url


def fetch_wrapper_build(package_url):
    """Build number and EULA hash of the distribution bundled in a wrapper VSIX."""
    build = zip_read(package_url, VSIX_BUILD_ENTRY).decode("utf-8", "replace").strip()
    match = re.search(r"(\d+(?:\.\d+)+)$", build)
    if not match:
        raise RuntimeError("unexpected build.txt contents: " + build)
    eula = hashlib.sha256(zip_read(package_url, VSIX_EULA_ENTRY)).hexdigest()[:16]
    return match.group(1), eula


def probe_asset(version, name):
    """Range-probe one asset; returns (ok, human size)."""
    req = urllib.request.Request(ASSET_URL.format(version=version, name=name))
    req.add_header("User-Agent", "zed-intellij-version-check")
    req.add_header("Range", "bytes=0-0")
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            content_range = resp.headers.get("Content-Range", "")
            total = int(content_range.rsplit("/", 1)[-1]) if "/" in content_range else 0
            return True, ("{:.1f} MB".format(total / 1e6) if total else "?? MB")
    except urllib.error.HTTPError as err:
        return False, "HTTP {}".format(err.code)
    except urllib.error.URLError as err:
        return False, str(err.reason)


def build_key(version):
    return tuple(int(part) for part in version.split("."))


def ordered(a, b):
    """True when build 'a' is newer than 'b' (build numbers are dotted ints)."""
    return build_key(a) > build_key(b)


def main():
    quiet = "--quiet" in sys.argv[1:]

    with open(SERVER_SRC, encoding="utf-8") as handle:
        source = handle.read()
    match = re.search(r'SERVER_VERSION: &' + "'" + r'static str = "([^"]+)"', source)
    if not match:
        print("error: SERVER_VERSION not found in " + SERVER_SRC, file=sys.stderr)
        return 2
    pin = match.group(1)
    wrapper = re.search(r"wrapper (\d+\.\d+\.\d+)", source)
    pinned_eula = re.search(r'EULA_SHA256_16: &' + "'" + r'static str = "([^"]+)"', source)

    try:
        wrapper_version, wrapper_date, package_url = fetch_marketplace()
    except Exception as err:
        print("error: " + repr(err), file=sys.stderr)
        return 2
    if not package_url:
        print(
            "error: marketplace returned no {} asset".format(VSIX_PACKAGE_ASSET),
            file=sys.stderr,
        )
        return 2
    try:
        newest_build, newest_eula = fetch_wrapper_build(package_url)
    except Exception as err:
        print(
            "error: could not read the build out of wrapper {}: {}".format(
                wrapper_version, repr(err)
            ),
            file=sys.stderr,
        )
        return 2

    pinned_assets = [(label, probe_asset(pin, n.format(v=pin))) for label, n in ASSETS]
    newest_assets = (
        [
            (label, probe_asset(newest_build, n.format(v=newest_build)))
            for label, n in ASSETS
        ]
        if newest_build != pin
        else pinned_assets
    )

    def asset_line(assets):
        return "  ".join(
            "{} {} {}".format(label, size, "ok" if ok else "MISSING")
            for label, (ok, size) in assets
        )

    if not quiet:
        print(
            "pin          {}  (wrapper {}, eula {})".format(
                pin,
                wrapper.group(1) if wrapper else "?",
                pinned_eula.group(1) if pinned_eula else "?",
            )
        )
        print(
            "newest build {}  (wrapper {}, published {}, eula {})".format(
                newest_build, wrapper_version, wrapper_date, newest_eula
            )
        )
        print("assets pin   " + asset_line(pinned_assets))
        if newest_build != pin:
            print("assets new   " + asset_line(newest_assets))

    problems, hints = [], []
    if ordered(newest_build, pin):
        problems.append(
            "newer build published: {} (wrapper {})".format(newest_build, wrapper_version)
        )
        missing = [label for label, (ok, _) in newest_assets if not ok]
        if missing:
            problems.append(
                "but {} assets are missing for {} -- do not bump yet".format(
                    newest_build, ", ".join(missing)
                )
            )
        else:
            hints.append(
                "bump SERVER_VERSION to {}, then extension.toml + Cargo.toml together".format(
                    newest_build
                )
            )
            if pinned_eula and pinned_eula.group(1) == newest_eula:
                hints.append(
                    "EULA unchanged, fallback hash stays: EULA_SHA256_16 = " + newest_eula
                )
            else:
                hints.append("re-derive the fallback hash: EULA_SHA256_16 = " + newest_eula)
    elif ordered(pin, newest_build):
        hints.append(
            "pin {} is ahead of the published build {} -- intentional?".format(
                pin, newest_build
            )
        )

    missing = [label for label, (ok, _) in pinned_assets if not ok]
    if missing:
        problems.append("pinned asset(s) unavailable: " + ", ".join(missing))

    if newest_build == pin and wrapper and wrapper.group(1) != wrapper_version:
        hints.append(
            "comment cites wrapper {}, marketplace is {} (same build, packaging only)".format(
                wrapper.group(1), wrapper_version
            )
        )
    if (
        newest_build == pin
        and pinned_eula
        and pinned_eula.group(1) != newest_eula
    ):
        hints.append(
            "fallback EULA hash is stale: {} -> {}".format(
                pinned_eula.group(1), newest_eula
            )
        )

    if problems:
        print("verdict      OUTDATED -- " + "; ".join(problems))
        for hint in hints:
            print("             " + hint)
        return 1

    print("verdict      up to date")
    for hint in hints:
        print("             " + hint)
    return 0


if __name__ == "__main__":
    sys.exit(main())
