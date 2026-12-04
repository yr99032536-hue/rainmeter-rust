"""Exercise Windows profile loading, activation, moving, failed live reloads and Lua fault cleanup."""
import argparse
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import subprocess
import tempfile
import time


def wait_for(check):
    for _ in range(200):
        if value := check():
            return value
        time.sleep(0.04)
    raise AssertionError(f"Timed out waiting for {check.__name__}")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    exe = str(cli.parse_args().exe.resolve(strict=True))
    ui = ctypes.WinDLL("user32", use_last_error=True)
    ui.FindWindowW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
    ui.FindWindowW.restype = wintypes.HWND
    ui.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
    ui.IsWindowVisible.argtypes = [wintypes.HWND]
    ui.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    ui.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND, ctypes.c_int, ctypes.c_int,
                                ctypes.c_int, ctypes.c_int, wintypes.UINT]
    ui.GetGuiResources.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    ui.GetGuiResources.restype = wintypes.DWORD
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]

    with tempfile.TemporaryDirectory(prefix="rainmeter-isolation-") as temp:
        root = Path(temp) / "skins"
        profile = Path(temp) / "Rainmeter.ini"
        trace = Path(temp) / "check.tsv"
        env = dict(os.environ, LOCALAPPDATA=temp, RAINMETER_RUST_PROFILE=str(profile))
        log = Path(temp) / "Rainmeter Rust/logs/skin-errors.log"
        box = "[Box]\nMeter=Image\nW=40\nH=32\nSolidColor=25,80,255,255\n"
        header = "[Rainmeter]\nUpdate=250\nDragGroup=Friends\n"
        bad = "[Lua]\nMeasure=Script\nScriptFile=Unused.lua\n"
        missing = "[Missing]\nMeasure=Plugin\nPlugin=NoSuchFixturePlugin\n"

        def create(config, name, source):
            file = root / config / name
            file.parent.mkdir(exist_ok=True, parents=True)
            file.write_text(source, encoding="utf-8")
            return file

        def window(file):
            return ui.FindWindowW("RainmeterRustWidget", str(file))

        def position(handle):
            rect = wintypes.RECT()
            assert ui.GetWindowRect(handle, ctypes.byref(rect))
            return rect.left, rect.top

        def logged(text):
            return log.exists() and text in log.read_text(encoding="utf-8")

        plugin = create("Plugin", "Plugin.ini", header + missing + box)
        lua = create("Lua", "Lua.ini", header + bad + box)
        (Path(temp) / "Launcher.inc").write_text(box +
                'LeftMouseUpAction=[!ActivateConfig "Target" "A.ini"]\n', encoding="utf-8")
        launcher = create("Launcher", "Launcher.ini", header + "@Include=#SETTINGSPATH#Launcher.inc\n")
        target = create("Target", "A.ini", header + box +
                        'LeftMouseUpAction=[!ActivateConfig "Target" "B.ini"]\n')
        variant = create("Target", "B.ini", header + missing + box)
        late_fault = create(
            "LateFault", "LateFault.ini",
            header + box + "[Lua]\nMeasure=Script\nScriptFile=LateFault.lua\n",
        )
        create(
            "LateFault", "LateFault.lua",
            'count = 0\nfunction Update()\n count = count + 1\n'
            ' if count == 3 then error("late lifecycle failure") end\n return count\nend\n',
        )

        def send(*command):
            subprocess.run([exe, *command], capture_output=True, env=env, check=True, timeout=10)

        profile_header = f"[Rainmeter]\nSkinPath={root}\\\n"
        failures = "[Absent]\nActive=99\n[Lua]\nActive=1\n[Plugin]\nActive=1\n"
        config = (profile_header + failures + "[Launcher]\nActive=1\nWindowX=-800\nWindowY=-800\nKeepOnScreen=0\n" +
                  "[Target]\nActive=0\nWindowX=-710\nWindowY=-730\n"
                  "[LateFault]\nActive=0\nWindowX=-800\nWindowY=-800\nKeepOnScreen=0\n")
        profile.write_text(config, encoding="utf-16")
        args = [exe, "--profile", str(profile), "--plugin-dir", temp]
        checked = subprocess.run(args + ["--check", "--profile-trace", str(trace)],
                                 capture_output=True, env=env, timeout=10)
        assert checked.returncode == 1
        report = trace.read_text(encoding="utf-8")
        assert f"parsed\t{launcher}" in report and f"error\t{lua}" in report
        process = subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            launch_hwnd = wait_for(lambda: window(launcher))
            wait_for(lambda: ui.IsWindowVisible(launch_hwnd))
            wait_for(lambda: logged("NoSuchFixturePlugin"))
            assert logged("Unused.lua") and logged("absent")
            assert not window(lua) and not window(plugin)
            ui.SendMessageW(launch_hwnd, 0x0202, 0, (5 << 16) | 5)
            target_hwnd = wait_for(lambda: window(target))
            assert position(target_hwnd) == (-710, -730), position(target_hwnd)
            proposed = wintypes.RECT(-756, -729, -716, -697)
            ui.SendMessageW(launch_hwnd, 0x0216, 0, ctypes.addressof(proposed))
            assert proposed.right == -710, proposed.right
            ui.SendMessageW(target_hwnd, 0x0202, 0, (5 << 16) | 5)
            wait_for(lambda: logged(str(variant)))
            assert window(target) == target_hwnd and not window(variant)
            ui.SendMessageW(launch_hwnd, 0x0231, 0, 0)
            assert ui.SetWindowPos(launch_hwnd, None, -780, -770, 0, 0, 0x0015)
            ui.SendMessageW(launch_hwnd, 0x0232, 0, 0)
            wait_for(lambda: "WindowX=-780" in profile.read_text(encoding="utf-16"))
            assert position(target_hwnd) == (-710, -730)
            target.write_text(header + bad + box, encoding="utf-8")
            wait_for(lambda: any(str(target) in line and "Unused.lua" in line
                                for line in log.read_text(encoding="utf-8").splitlines()))
            assert window(target) == target_hwnd and window(launcher) == launch_hwnd
            target.write_text(header + box.replace("W=40", "W=64"), encoding="utf-8")

            def resized():
                rect = wintypes.RECT()
                return ui.GetWindowRect(window(target), ctypes.byref(rect)) and rect.right - rect.left == 64

            wait_for(resized)
            process_handle = kernel.OpenProcess(0x0400, False, process.pid)
            assert process_handle, ctypes.get_last_error()
            try:
                initial_gdi = ui.GetGuiResources(process_handle, 0)
                assert initial_gdi > 0
                for attempt in range(1, 7):
                    send("!ActivateConfig", "LateFault", late_fault.name)
                    wait_for(lambda: window(late_fault))

                    def fault_finished():
                        errors = log.read_text(encoding="utf-8").count("late lifecycle failure")
                        return not window(late_fault) and errors == attempt

                    wait_for(fault_finished)
                    wait_for(lambda: ui.GetGuiResources(process_handle, 0) == initial_gdi)
                assert window(launcher) == launch_hwnd and window(target)
            finally:
                kernel.CloseHandle(process_handle)
            send("!Quit")
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)
        profile.write_text(profile_header + failures, encoding="utf-16")
        assert subprocess.run(args, capture_output=True, env=env, timeout=10).returncode == 1
        assert subprocess.run(
            [exe, "--skin", str(late_fault), "--x", "-800", "--y", "-800"],
            capture_output=True, env=env, timeout=10,
        ).returncode == 1
        print("PASS: partial startup, strict check, diagnostics, saved position, neighbor snap, independent drag, "
              "failed variant, failed and repaired live edit, late Lua error isolation and cleanup, "
              "and all-invalid startup")


if __name__ == "__main__":
    main()
