"""CopyCat 打包脚本：生成 CCPAYL2（含 SHA-256 完整性校验）的单文件便携版与安装版。

内嵌负载仅包含原生 Rust 运行所需文件（零 Python 依赖）：
  - CopyCat.exe
  - WebView2Loader.dll
  - onnxruntime.dll + VC++ 2015-2022 运行库 (msvcp140 / msvcp140_1 / vcruntime140 / vcruntime140_1)
  - models/ (ch_PP-OCRv5_det_mobile.onnx, ch_PP-OCRv5_rec_mobile.onnx, ppocrv5_keys.txt)
  - 使用说明.md
"""
import gzip
import hashlib
import io
import os
import shutil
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


def main():
    os.makedirs(DIST, exist_ok=True)
    shutil.copy2(COPYCAT_EXE, os.path.join(DIST, "CopyCat.exe"))

    payload, raw_size, sha, files = build_payload()
    print(f"Payload files: {len(files)}")
    print(f"Uncompressed : {raw_size:,} bytes ({raw_size / 1024 / 1024:.2f} MiB)")
    print(f"Compressed   : {len(payload):,} bytes ({len(payload) / 1024 / 1024:.2f} MiB)")
    print(f"SHA-256      : {sha.hex()}")

    portable_out = os.path.join(DIST, "CopyCat-便携版.exe")
    setup_out = os.path.join(DIST, "CopyCat-Setup.exe")
    p_sz = write_sfx(LAUNCHER_EXE, portable_out, payload, raw_size, sha)
    s_sz = write_sfx(INSTALLER_EXE, setup_out, payload, raw_size, sha)
    print(f"Portable exe : {p_sz:,} bytes ({p_sz / 1024 / 1024:.2f} MiB) -> {portable_out}")
    print(f"Setup exe    : {s_sz:,} bytes ({s_sz / 1024 / 1024:.2f} MiB) -> {setup_out}")

    if os.path.isdir(DESKTOP):
        # 两个产物都要同步到桌面（之前只拷了便携版，导致桌面 Setup 还是旧包）
        for name in ("CopyCat-便携版.exe", "CopyCat-Setup.exe"):
            shutil.copy2(os.path.join(DIST, name), os.path.join(DESKTOP, name))
            print(f"Deployed     : {os.path.join(DESKTOP, name)}")


if __name__ == "__main__":
    main()
