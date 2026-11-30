import os
import sys
import shutil
import zipfile
import subprocess
import re


def speak(text):
    try:
        print(f"[PACKER] Voice notification: {text.encode('ascii', errors='replace').decode('ascii')}")
    except Exception:
        pass
    try:
        import win32com.client
        sapi_voice = win32com.client.Dispatch("SAPI.SpVoice")
        sapi_voice.Speak(text)
    except Exception:
        pass


def get_zablind_version():
    try:
        config_path = os.path.join(
            os.path.dirname(os.path.abspath(__file__)),
            "zablind_main",
            "zablind",
            "config.js",
        )
        if os.path.exists(config_path):
            with open(config_path, "r", encoding="utf-8") as f:
                content = f.read()
            m = re.search(r"version:\s*['\"]([^'\"]+)['\"]", content)
            if m:
                return m.group(1)
    except Exception as e:
        print(f"[VERSION] Error reading version: {e}")
    return "2.0"


def get_cargo_exe():
    cargo_exe = os.path.join(os.path.expanduser("~"), ".cargo", "bin", "cargo.exe")
    if os.path.isfile(cargo_exe):
        return cargo_exe
    found = shutil.which("cargo")
    return found or "cargo"


def get_cargo_env():
    env = os.environ.copy()
    cargo_bin = os.path.join(os.path.expanduser("~"), ".cargo", "bin")
    if os.path.isdir(cargo_bin):
        cur_path = env.get("PATH", "")
        if cargo_bin.lower() not in cur_path.lower():
            env["PATH"] = f"{cargo_bin}{os.pathsep}{cur_path}"
    return env


def main():
    version = get_zablind_version()
    installer_name = f"ZablindInstaller_v{version}"
    print("==================================================")
    print("  ZABLIND NATIVE RUST RELEASE PACKAGER  ")
    print("==================================================")
    speak("Starting Zablind native release packaging.")

    root_dir = os.path.dirname(os.path.abspath(__file__))
    native_dir = os.path.join(root_dir, "zablind_native")
    release_dir = os.path.join(native_dir, "target", "release")
    call_dir = os.path.join(root_dir, "zablind_call")
    cargo_env = get_cargo_env()
    cargo_exe = get_cargo_exe()

    # 1. Build ZablindCallHandler.exe first (embedded by zablind-installer/build.rs)
    print("\n--- 1. Building ZablindCallHandler.exe (Native Rust) ---")
    try:
        subprocess.run(
            [cargo_exe, "build", "--release", "-p", "zablind-call"],
            cwd=native_dir,
            env=cargo_env,
            check=True,
        )
        print("[PACKER] Successfully built zablind-call release binary.")
    except Exception as e:
        print(f"[ERROR] Failed to build ZablindCallHandler.exe: {e}")
        speak("Packaging failed. Could not compile Call Handler.")
        sys.exit(1)

    exe_file = os.path.join(release_dir, "zablind-call.exe")
    shutil.copy2(exe_file, os.path.join(call_dir, "ZablindCallHandler.exe"))
    bin_dir = os.path.join(root_dir, "zablind_main", "zablind", "bin")
    os.makedirs(bin_dir, exist_ok=True)
    shutil.copy2(exe_file, os.path.join(bin_dir, "ZablindCallHandler.exe"))

    # 2. Build ZablindInstaller.exe (embeds ZablindCallHandler.exe + zablind_main assets)
    print(f"\n--- 2. Building {installer_name}.exe (Native Rust) ---")
    try:
        subprocess.run(
            [cargo_exe, "build", "--release", "-p", "zablind-installer"],
            cwd=native_dir,
            env=cargo_env,
            check=True,
        )
        inst_built = os.path.join(release_dir, "zablind-installer.exe")
        shutil.copy2(inst_built, os.path.join(root_dir, f"{installer_name}.exe"))
        shutil.copy2(inst_built, os.path.join(root_dir, "ZablindInstaller.exe"))
        print(f"[PACKER] Successfully built {installer_name}.exe and ZablindInstaller.exe")
    except Exception as e:
        print(f"[ERROR] Failed to build {installer_name}.exe: {e}")
        speak("Packaging failed. Could not compile installer.")
        sys.exit(1)

    # 3. Create zablind_release.zip
    print("\n--- 3. Packaging zablind_release.zip ---")
    zip_path = os.path.join(root_dir, "zablind_release.zip")
    if os.path.exists(zip_path):
        os.remove(zip_path)

    try:
        with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED) as zipf:
            zipf.write(os.path.join(call_dir, "ZablindCallHandler.exe"), "ZablindCallHandler.exe")
            zipf.write(
                os.path.join(root_dir, "zablind_main", "preload-wrapper.js"),
                "preload-wrapper.js",
            )
            zipf.write(
                os.path.join(root_dir, "zablind_main", "html", "popup-viewer.html"),
                "popup-viewer.html",
            )

            zablind_src = os.path.join(root_dir, "zablind_main", "zablind")
            for root, dirs, files in os.walk(zablind_src):
                if "__pycache__" in dirs:
                    dirs.remove("__pycache__")
                for file in files:
                    if file.lower() == "zablindcallhandler.exe":
                        continue
                    if file.endswith((".pyc", ".tmp")):
                        continue
                    file_path = os.path.join(root, file)
                    arcname = os.path.relpath(file_path, zablind_src)
                    zipf.write(file_path, os.path.join("zablind", arcname))

        print(f"[PACKER] Successfully created {zip_path}")
    except Exception as e:
        print(f"[ERROR] Failed to create release zip: {e}")
        speak("Packaging failed. Could not compress release files.")
        sys.exit(1)

    speak("Zablind packaging completed successfully. Installer and update zip files are ready.")
    print("\n==================================================")
    print("Build finished successfully!")
    print("Files created:")
    print(f"  - {os.path.join(root_dir, f'{installer_name}.exe')} (Installer)")
    print(f"  - {os.path.join(root_dir, 'zablind_release.zip')} (Upload this to GitHub Releases!)")
    print("==================================================")


if __name__ == "__main__":
    main()
