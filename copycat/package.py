"""CopyCat 打包脚本：生成 CCPAYL2（含 SHA-256 完整性校验）的单文件便携版与安装版。

内嵌负载仅包含原生 Rust 运行所需文件（零 Python 依赖）：
  - CopyCat.exe
  - WebView2Loader.dll
  - onnxruntime.dll + VC++ 2015-2022 运行库 (msvcp140 / msvcp140_1 / vcruntime140 / vcruntime140_1)
  - models/ (ch_PP-OCRv5_det_mobile.onnx, ch_PP-OCRv5_rec_mobile.onnx, ppocrv5_keys.txt)
  - 使用说明.md
"""
import argparse
import datetime
import gzip
import hashlib
import io
import json
import os
import shutil
import subprocess
import struct
import tarfile

ROOT = os.path.dirname(os.path.abspath(__file__))
WS = os.path.dirname(ROOT)
DIST = os.path.join(ROOT, "dist")
COPYCAT_EXE = os.path.join(ROOT, "target", "release", "copycat.exe")
LAUNCHER_EXE = os.path.join(WS, "launcher", "target", "release", "launcher.exe")
INSTALLER_EXE = os.path.join(WS, "launcher", "target", "release", "installer.exe")
# 稳定的运行时目录：copycat/runtime/onnxruntime.dll（不再依赖已废弃的 Python stage）
ORT_DLL = os.path.join(ROOT, "runtime", "onnxruntime.dll")
MODELS_DIR = os.path.join(ROOT, "models")
WV2_DLL = os.path.join(DIST, "WebView2Loader.dll")
DOC_MD = os.path.join(DIST, "使用说明.md")
DESKTOP = os.path.join(os.path.expanduser("~"), "Desktop")

MAGIC_V2 = b"CCPAYL2\x00"


def verify_deps_manifest():
    mp = os.path.join(ROOT, "deps-manifest.json")
    if not os.path.isfile(mp):
        print("Warning      : deps-manifest.json not found, skipping external binary verification")
        return
    with open(mp, "r", encoding="utf-8") as rf:
        manifest = json.load(rf)
    for entry in manifest.get("files", []):
        p = os.path.join(ROOT, entry["path"].replace("/", os.sep))
        if not os.path.isfile(p):
            if entry.get("required", True):
                raise FileNotFoundError(f"Missing required dependency: {p}")
            continue
        actual_size = os.path.getsize(p)
        actual_sha = sha256_file(p)
        if actual_size != entry["size"] or actual_sha != entry["sha256"].lower():
            raise RuntimeError(
                f"Dependency integrity mismatch for {entry['path']}: "
                f"got size={actual_size} sha256={actual_sha}, "
                f"expected size={entry['size']} sha256={entry['sha256']}"
            )
    print(f"Deps verified: {len(manifest.get('files', []))} entries matched deps-manifest.json")


def build_payload():
    files = [
        (COPYCAT_EXE, "./CopyCat.exe"),
        (WV2_DLL, "./WebView2Loader.dll"),
        (ORT_DLL, "./onnxruntime.dll"),
        (DOC_MD, "./使用说明.md"),
        (os.path.join(MODELS_DIR, "ch_PP-OCRv5_det_mobile.onnx"), "./models/ch_PP-OCRv5_det_mobile.onnx"),
        (os.path.join(MODELS_DIR, "ch_PP-OCRv5_rec_mobile.onnx"), "./models/ch_PP-OCRv5_rec_mobile.onnx"),
        (os.path.join(MODELS_DIR, "ppocrv5_keys.txt"), "./models/ppocrv5_keys.txt"),
    ]
    # 可选随包带上韩文 PP-OCRv5 识别模型（约 12.8 MiB，共享同一 det 模型）
    for kr_fn in ("korean_PP-OCRv5_mobile_rec.onnx", "ppocrv5_korean_dict.txt"):
        kp = os.path.join(MODELS_DIR, kr_fn)
        if os.path.isfile(kp):
            files.append((kp, f"./models/{kr_fn}"))
    # 随包带上 VC++ 运行库，确保未安装 VC++ Redistributable 的纯净 Windows 也能加载 onnxruntime.dll
    sys32 = os.path.join(os.environ.get("WINDIR", r"C:\Windows"), "System32")
    for dll in ("msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll"):
        p = os.path.join(sys32, dll)
        if os.path.isfile(p):
            files.append((p, f"./{dll}"))
        else:
            raise FileNotFoundError(f"Missing VC runtime DLL: {p}")

    for src, _ in files:
        if not os.path.isfile(src):
            raise FileNotFoundError(f"Missing payload file: {src}")

    raw_size = 0
    buf = io.BytesIO()
    with gzip.GzipFile(fileobj=buf, mode="wb", compresslevel=9, mtime=0) as gz:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.USTAR_FORMAT) as tf:
            for src, arcname in files:
                st = os.stat(src)
                raw_size += st.st_size
                ti = tarfile.TarInfo(name=arcname)
                ti.size = st.st_size
                ti.mode = 0o755 if arcname.endswith((".exe", ".dll")) else 0o644
                ti.mtime = 0
                with open(src, "rb") as rf:
                    tf.addfile(ti, rf)
    payload = buf.getvalue()
    sha = hashlib.sha256(payload).digest()
    return payload, raw_size, sha, files


def write_sfx(stub_path, out_path, payload, raw_size, sha):
    with open(stub_path, "rb") as sf:
        stub = sf.read()
    footer = struct.pack("<QQ32s8s", len(payload), raw_size, sha, MAGIC_V2)
    with open(out_path, "wb") as wf:
        wf.write(stub)
        wf.write(payload)
        wf.write(footer)
    return os.path.getsize(out_path)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as rf:
        for chunk in iter(lambda: rf.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def git_short_head(repo_dir):
    try:
        out = subprocess.check_output(
            ["git", "-C", repo_dir, "rev-parse", "--short", "HEAD"],
            stderr=subprocess.DEVNULL,
            text=True,
        )
        return out.strip()
    except Exception:
        return "unknown"


def archive_version(version, portable_src, setup_src, payload_sha_hex, summary):
    # 存到工作区旁的 CopyCat-Archives/<version>/，绝不覆盖旧版，也不把 EXE 提交进 Git 历史
    if os.path.basename(WS).lower() == "copycat-github":
        arch_root = os.path.join(os.path.dirname(WS), "CopyCat-Archives")
    else:
        arch_root = os.path.join(WS, "CopyCat-Archives")
    ver_dir = os.path.join(arch_root, version)
    os.makedirs(ver_dir, exist_ok=True)
    p_dst = os.path.join(ver_dir, "CopyCat-Portable.exe")
    s_dst = os.path.join(ver_dir, "CopyCat-Setup.exe")
    shutil.copy2(portable_src, p_dst)
    shutil.copy2(setup_src, s_dst)
    p_sha = sha256_file(p_dst)
    s_sha = sha256_file(s_dst)
    with open(os.path.join(ver_dir, "SHA256SUMS.txt"), "w", encoding="utf-8") as wf:
        wf.write(f"{p_sha}  CopyCat-Portable.exe\n")
        wf.write(f"{s_sha}  CopyCat-Setup.exe\n")
        wf.write(f"{payload_sha_hex}  payload (CCPAYL2)\n")
    with open(os.path.join(ver_dir, "VERSION.txt"), "w", encoding="utf-8") as wf:
        wf.write(f"version: {version}\n")
        wf.write(f"date: {datetime.date.today().isoformat()}\n")
        wf.write(f"git_head: {git_short_head(ROOT)}\n")
        wf.write(f"portable_size: {os.path.getsize(p_dst)}\n")
        wf.write(f"setup_size: {os.path.getsize(s_dst)}\n")
        if summary:
            wf.write(f"summary: {summary}\n")
    print(f"Archived     : {ver_dir}")


def main():
    ap = argparse.ArgumentParser(description="Build CopyCat single-file portable & setup packages")
    ap.add_argument("--version", help="Archive build artifacts under CopyCat-Archives/<version>/")
    ap.add_argument("--summary", default="", help="Optional short summary written to VERSION.txt")
    ap.add_argument("--no-desktop", action="store_true", help="Do not copy outputs to Desktop")
    args = ap.parse_args()

    os.makedirs(DIST, exist_ok=True)
    verify_deps_manifest()
    shutil.copy2(COPYCAT_EXE, os.path.join(DIST, "CopyCat.exe"))

    payload, raw_size, sha, files = build_payload()
    print(f"Payload files: {len(files)}")
    print(f"Uncompressed : {raw_size:,} bytes ({raw_size / 1024 / 1024:.2f} MiB)")
    print(f"Compressed   : {len(payload):,} bytes ({len(payload) / 1024 / 1024:.2f} MiB)")
    print(f"SHA-256      : {sha.hex()}")

    portable_out = os.path.join(DIST, "CopyCat-便携版.exe")
    portable_en = os.path.join(DIST, "CopyCat-Portable.exe")
    setup_out = os.path.join(DIST, "CopyCat-Setup.exe")
    p_sz = write_sfx(LAUNCHER_EXE, portable_out, payload, raw_size, sha)
    shutil.copy2(portable_out, portable_en)
    s_sz = write_sfx(INSTALLER_EXE, setup_out, payload, raw_size, sha)
    print(f"Portable exe : {p_sz:,} bytes ({p_sz / 1024 / 1024:.2f} MiB) -> {portable_en}")
    print(f"Setup exe    : {s_sz:,} bytes ({s_sz / 1024 / 1024:.2f} MiB) -> {setup_out}")

    sums_path = os.path.join(DIST, "SHA256SUMS.txt")
    with open(sums_path, "w", encoding="utf-8") as wf:
        wf.write(f"{sha256_file(portable_en)}  CopyCat-Portable.exe\n")
        wf.write(f"{sha256_file(setup_out)}  CopyCat-Setup.exe\n")
        wf.write(f"{sha.hex()}  payload (CCPAYL2)\n")
    print(f"Checksums    : {sums_path}")

    if args.version:
        archive_version(args.version, portable_en, setup_out, sha.hex(), args.summary)

    if not args.no_desktop and os.path.isdir(DESKTOP):
        for name in ("CopyCat-便携版.exe", "CopyCat-Portable.exe", "CopyCat-Setup.exe"):
            shutil.copy2(os.path.join(DIST, name), os.path.join(DESKTOP, name))
            print(f"Deployed     : {os.path.join(DESKTOP, name)}")


if __name__ == "__main__":
    main()
