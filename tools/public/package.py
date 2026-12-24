#!/usr/bin/env python3
# SPDX-License-Identifier: LGPL-3.0-or-later
"""Build a native dynamic SDK from the checked public source manifest. No uploads."""

import argparse
import gzip
from hashlib import sha256
import io
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
MACHINES = {"x86_64": "Advanced Micro Devices X86-64", "aarch64": "AArch64"}
LIB = "lib/libde265.so.0"
LINK = "lib/libde265.so"
MAIN10 = "fe72f82499d563653fb5a4cd1c3ed1fba9f0b9c043f50751c1f4bfbb2eb73226"
COPIES = {
    "COPYING": "COPYING", "COPYING.LESSER": "COPYING.LESSER", "NOTICE": "NOTICE",
    "C-API.md": "docs/C-API.md",
    "decode.c": "crates/de265-ffi/examples/decode.c",
    "gstde265sdk.c": "crates/de265-ffi/examples/gstde265sdk.c",
    **{f"include/libde265/{h}": f"crates/de265-ffi/include/libde265/{h}"
       for h in ("de265.h", "de265-version.h")},
    **{f"lib/cmake/libde265/{f}": f"crates/de265-ffi/cmake/{f}"
       for f in ("libde265-config.cmake", "libde265-config-version.cmake")},
}


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def checksums(files):
    return "".join(f"{sha256(data).hexdigest()}  {name}\n"
                   for name, data in sorted(files.items())).encode()


def sources(root):
    # Only reviewed paths can enter the build. Ignore untracked files and Cargo output.
    manifest = root / "SHA256SUMS"
    require(manifest.is_file() and not manifest.is_symlink(), "Use a public source snapshot")
    listing = manifest.read_bytes()
    files = {}
    for line in listing.decode().splitlines():
        digest, sep, name = line.partition("  ")
        require(sep and re.fullmatch(r"[a-zA-Z0-9._/-]+", name) and name != "SHA256SUMS"
                and all(p not in ("", ".", "..", ".git") for p in name.split("/")), line)
        path = root / name
        require(path.resolve() == path and path.is_file(), f"Expected regular source file: {name}")
        data = path.read_bytes()
        require(sha256(data).hexdigest() == digest, f"Source checksum mismatch: {name}")
        files[name] = data
    require(checksums(files) == listing and ".github/workflows/public.yml" in files,
            "Expected a sorted, unique public source manifest")
    files["SHA256SUMS"] = listing
    if (root / ".git").exists():
        tracked = subprocess.check_output(["git", "ls-files", "-z"], cwd=root)
        require(sorted(files) == sorted(tracked.decode().rstrip("\0").split("\0")),
                "Tracked file list differs from the public manifest")
    return files


def archive(path, prefix, files, work, *, sdk=False):
    # Normalize owner, modes and timestamps. Only the one relative linker symlink
    # is allowed. Read every member back before using the extracted copy.
    members = sorted([*files, LINK] if sdk else files)
    with path.open("xb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, compresslevel=9, mtime=0) as gz:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tar:
            for name in members:
                item = tarfile.TarInfo(f"{prefix}/{name}")
                if sdk and name == LINK:
                    item.type, item.linkname, item.mode = tarfile.SYMTYPE, Path(LIB).name, 0o777
                    tar.addfile(item)
                else:
                    item.mode = 0o755 if name.endswith(".sh") or name == LIB else 0o644
                    item.size = len(files[name])
                    tar.addfile(item, io.BytesIO(files[name]))
    root = work / prefix
    root.mkdir()
    with tarfile.open(path) as tar:
        require(tar.getnames() == [f"{prefix}/{n}" for n in members], "Archive inventory mismatch")
        for name, entry in zip(members, tar, strict=True):
            dest = root / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            if sdk and name == LINK:
                require(entry.issym() and entry.linkname == Path(LIB).name, "Unexpected SDK link")
                dest.symlink_to(entry.linkname)
            else:
                require(entry.isfile(), entry.name)
                data = tar.extractfile(entry).read()
                require(data == files[name], entry.name)
                dest.write_bytes(data)
                dest.chmod(entry.mode)
    subprocess.run(["sha256sum", "--strict", "--quiet", "--check", "SHA256SUMS"], cwd=root, check=True)
    return root


def check_avx2(lib, read):
    # Rust 1.85.0 can leave the target feature off an inner closure. Pixel
    # checks still pass in that case, but each intrinsic becomes a call.
    # Check the actual packaged code without depending on offsets or counts
    # of individual instructions, or requiring an AVX2 host to run them.
    passes = []
    for line in read("nm", "-S", "-n", "-C", lib).splitlines():
        if "de265_simd::x86::inverse_large::pass" in line:
            start, size = (int(x, 16) for x in line.split()[:2])
            passes.append((start, start + size))
    require(len(passes) == 2, "Review AVX2 inverse transform pass symbols for Rust 1.85.0")
    for start, end in passes:
        body = read("objdump", "-d", "-C", f"--start-address={start}", f"--stop-address={end}", lib)
        require("vpmaddwd" in body and not re.search(r"\bcallq?\s+.*::_mm256_", body),
                "Expected inlined AVX2 operations in both large inverse transforms")
    print("PASS  Both AVX2 inverse transforms use inlined vector operations", flush=True)


def sdk_files(src, sdk, arch, env, source, rust):
    def read(*args):
        return subprocess.check_output(args, env=env, text=True).strip()

    pc = "lib/pkgconfig/libde265.pc"
    expected = set(COPIES) | {"MD5-NOTICE", pc, LINK, LIB}
    paths = [p for p in sdk.rglob("*") if p.is_symlink() or not p.is_dir()]
    require({p.relative_to(sdk).as_posix() for p in paths} == expected, "Unexpected SDK inventory")
    require(os.readlink(sdk / LINK) == Path(LIB).name, "Expected a relative linker symlink")
    files = {}
    for name in expected - {LINK}:
        path = sdk / name
        require(path.is_file() and not path.is_symlink(), name)
        files[name] = path.read_bytes()
    for name, original in COPIES.items():
        require(files[name] == (src / original).read_bytes(), name)
    require(b"Alexander Peslyak" in files["MD5-NOTICE"] and b"Redistribution" in files["MD5-NOTICE"]
            and files["MD5-NOTICE"] in (src / "crates/de265-core/src/recon/md5.rs").read_bytes(),
            "Check the MD5 notice")
    notices = Path(read("rustc", "--print", "sysroot")) / "share/doc/rust"
    for name in ("COPYRIGHT", "LICENSE-APACHE", "LICENSE-MIT"):
        data = (notices / name).read_bytes()
        require(data, f"Empty Rust notice: {name}")
        files[f"toolchain-notices/rust/{name}"] = data

    lib = sdk / LIB
    if arch == "x86_64":
        check_avx2(lib, read)
    header = read("readelf", "-h", lib)
    require("ELF64" in header and "little endian" in header and MACHINES[arch] in header,
            "Unexpected ELF architecture")
    dynamic = read("readelf", "-d", lib)
    require(not re.search(r"\((?:RPATH|RUNPATH)\)", dynamic), "Unexpected runtime search path")
    deps = re.findall(r"\(NEEDED\).*?\[(.*?)\]", dynamic)
    loader = {"x86_64": "ld-linux-x86-64.so.2", "aarch64": "ld-linux-aarch64.so.1"}[arch]
    require("libc.so.6" in deps and set(deps) <= {loader, "libc.so.6", "libgcc_s.so.1", "libm.so.6",
                                                   "libpthread.so.0", "libdl.so.2", "librt.so.1"},
            f"Review dynamic dependencies: {deps}")
    versions = set(re.findall(r"(?:GLIBC|GCC)_[0-9.]+", read("readelf", "-V", lib)))
    require(any(v.startswith("GLIBC_") for v in versions), "No glibc version information")
    require(os.fsencode(src.parent) not in files[LIB] and os.fsencode(ROOT) not in files[LIB],
            "Local build path in library")
    files["BUILD.txt"] = "\n".join([
        f"{src.name} Linux {arch} dynamic SDK, C ABI 1.1.3, LGPL-3.0-or-later",
        "Corresponding source and shared library (SHA-256)",
        checksums({source.name: source.read_bytes(), LIB: files[LIB]}).decode().strip(),
        "", rust, read("cargo", "-V"), read("cc", "--version").splitlines()[0],
        read("ld", "--version").splitlines()[0], read("getconf", "GNU_LIBC_VERSION"),
        "NEEDED " + " ".join(sorted(deps)), "Version references " + " ".join(sorted(versions)),
        "", "Rebuild from the extracted source root with a clean environment and default SIMD.",
        f'export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$(pwd -P)={src.name}"',
        "sh tools/build-c-api.sh", "",
        "See docs/RELEASE.md in the matching source for installation, relinking and rollback.",
        "Keep COPYING, COPYING.LESSER, NOTICE, MD5-NOTICE and toolchain-notices/rust.",
        "Preserve lib/libde265.so -> libde265.so.0 and test in a new process.", "",
    ]).encode()
    print(files["BUILD.txt"].decode(), flush=True)
    files["SHA256SUMS"] = checksums(files)
    return files


def test_sdk(src, sdk, env):
    # A downstream client must load the unpacked .so, even if a system SDK is installed.
    work = sdk.parent
    client = work / "client"
    pkg = dict(env, PKG_CONFIG_LIBDIR="lib/pkgconfig")
    subprocess.run(["pkg-config", "--exact-version=1.1.3", "libde265"], cwd=sdk, env=pkg, check=True)
    flags = subprocess.check_output(["pkg-config", "--define-variable=prefix=.", "--cflags",
                                     "--libs", "libde265"], env=pkg, cwd=sdk, text=True).split()
    subprocess.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", "decode.c", *flags,
                    "-o", client], cwd=sdk, env=env, check=True)
    runtime = dict(env, LD_LIBRARY_PATH=str(sdk / "lib"), LD_BIND_NOW="1")
    linked = subprocess.check_output(["ldd", client], env=runtime, text=True)
    require(f"libde265.so.0 => {sdk / LIB} (" in linked, "Unexpected loader resolution")
    stream = src / "crates/de265-core/tests/data/main10.h265"
    yuv = work / "client.yuv"
    with stream.open("rb") as data, yuv.open("xb") as out:
        subprocess.run([client], env=runtime, stdin=data, stdout=out, check=True)
    require(sha256(yuv.read_bytes()).hexdigest() == MAIN10, "Main 10 output mismatch")
    subprocess.run(["sh", "tools/public/check-sdk.sh", sdk, stream, yuv], cwd=src, env=env, check=True)
    subprocess.run(["sh", "tools/public/check-motion.sh", sdk], cwd=src, env=env, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", required=True, choices=MACHINES)
    parser.add_argument("output", type=Path, help="new directory for the verified archives")
    args = parser.parse_args()
    require(not args.output.exists(), "Choose a new output directory")
    require(platform.system() == "Linux" and platform.machine() == args.arch, "Wrong native host")
    files = sources(ROOT)
    version = tomllib.loads(files["Cargo.toml"].decode())["workspace"]["package"]["version"]
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", version), "Check version")
    name = f"libde265-rs-{version}"
    with tempfile.TemporaryDirectory() as folder:
        work = Path(folder).resolve()
        env = {k: os.environ[k] for k in ("HOME", "PATH", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN")
               if k in os.environ}
        env.update(LC_ALL="C", RUSTUP_AUTO_INSTALL="0", CARGO_HOME=str(work / "cargo"),
                   CARGO_TARGET_DIR=str(work / "target"), TMPDIR=str(work))
        rust = subprocess.check_output(["rustc", "-Vv"], env=env, text=True).strip()
        require("release: 1.85.0" in rust.splitlines()
                and f"host: {args.arch}-unknown-linux-gnu" in rust.splitlines(), rust)
        dist = work / "dist"
        dist.mkdir()
        source = dist / f"{name}-source.tar.gz"
        src = archive(source, name, files, work)
        env["CARGO_ENCODED_RUSTFLAGS"] = f"--remap-path-prefix={src}={name}"
        subprocess.run(["sh", "tools/build-c-api.sh"], env=env, cwd=src, check=True)
        sdk = work / "target/de265"
        contents = sdk_files(src, sdk, args.arch, env, source, rust)
        prefix = f"{name}-linux-{args.arch}-gnu-sdk"
        packed = dist / f"{prefix}.tar.gz"
        installed = archive(packed, prefix, contents, work, sdk=True)
        test_sdk(src, installed, env)
        listing = checksums({p.name: p.read_bytes() for p in (source, packed)})
        (dist / "SHA256SUMS").write_bytes(listing)
        shutil.copytree(dist, args.output)
        print(listing.decode(), end="")


if __name__ == "__main__":
    main()
