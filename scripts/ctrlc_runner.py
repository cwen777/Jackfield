"""Run a Windows console child and deliver a graceful CTRL_C_EVENT on request.

Git Bash's `kill -INT` does not translate to a Windows console control event for
native processes, so this helper starts the relay binary in its own hidden
console, writes its Windows PID, and on seeing `--stop-file` spawns itself in
`--send-ctrl-c` mode to attach to that console and send CTRL_C_EVENT. The
helper exits with the child's exit code (low 8 bits).

This file is only used by scripts/e2e_acceptance.sh on Windows.
"""

import argparse
import ctypes
import msvcrt
import os
import subprocess
import sys
import time
from ctypes import wintypes

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

kernel32.FreeConsole.restype = wintypes.BOOL
kernel32.AttachConsole.argtypes = [wintypes.DWORD]
kernel32.AttachConsole.restype = wintypes.BOOL
kernel32.GenerateConsoleCtrlEvent.argtypes = [wintypes.DWORD, wintypes.DWORD]
kernel32.GenerateConsoleCtrlEvent.restype = wintypes.BOOL
kernel32.SetConsoleCtrlHandler.argtypes = [ctypes.c_void_p, wintypes.BOOL]
kernel32.SetConsoleCtrlHandler.restype = wintypes.BOOL
kernel32.CreateProcessW.argtypes = [
    wintypes.LPCWSTR,
    wintypes.LPWSTR,
    ctypes.c_void_p,
    ctypes.c_void_p,
    wintypes.BOOL,
    wintypes.DWORD,
    ctypes.c_void_p,
    wintypes.LPCWSTR,
    ctypes.c_void_p,
    ctypes.c_void_p,
]
kernel32.CreateProcessW.restype = wintypes.BOOL
kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
kernel32.WaitForSingleObject.restype = wintypes.DWORD
kernel32.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
kernel32.TerminateProcess.restype = wintypes.BOOL
kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
kernel32.GetExitCodeProcess.restype = wintypes.BOOL
kernel32.SetHandleInformation.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.DWORD]
kernel32.SetHandleInformation.restype = wintypes.BOOL

CREATE_NO_WINDOW = 0x08000000
STARTF_USESTDHANDLES = 0x00000100
HANDLE_FLAG_INHERIT = 0x1
CTRL_C_EVENT = 0
WAIT_OBJECT_0 = 0


class STARTUPINFOW(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("lpReserved", wintypes.LPWSTR),
        ("lpDesktop", wintypes.LPWSTR),
        ("lpTitle", wintypes.LPWSTR),
        ("dwX", wintypes.DWORD),
        ("dwY", wintypes.DWORD),
        ("dwXSize", wintypes.DWORD),
        ("dwYSize", wintypes.DWORD),
        ("dwXCountChars", wintypes.DWORD),
        ("dwYCountChars", wintypes.DWORD),
        ("dwFillAttribute", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("wShowWindow", wintypes.WORD),
        ("cbReserved2", wintypes.WORD),
        ("lpReserved2", ctypes.c_void_p),
        ("hStdInput", wintypes.HANDLE),
        ("hStdOutput", wintypes.HANDLE),
        ("hStdError", wintypes.HANDLE),
    ]


class PROCESS_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("hProcess", wintypes.HANDLE),
        ("hThread", wintypes.HANDLE),
        ("dwProcessId", wintypes.DWORD),
        ("dwThreadId", wintypes.DWORD),
    ]


def send_ctrl_c(pid: int) -> int:
    kernel32.FreeConsole()
    if not kernel32.AttachConsole(pid):
        return 2
    # The sender shares the target console, so ignore CTRL+C here and deliver
    # the event to every process attached to that console (the child relay).
    kernel32.SetConsoleCtrlHandler(None, True)
    ok = kernel32.GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0)
    kernel32.FreeConsole()
    return 0 if ok else 3


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--log", required=True)
    parser.add_argument("--pid-file", required=True)
    parser.add_argument("--stop-file", required=True)
    parser.add_argument("cmd", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    cmd = args.cmd[1:] if args.cmd and args.cmd[0] == "--" else args.cmd
    if not cmd:
        parser.error("missing command after --")

    # Children inherit the CTRL+C handling state: make sure it is enabled for
    # our child even when the parent shell started us with CTRL+C ignored.
    kernel32.SetConsoleCtrlHandler(None, False)

    log_fd = os.open(args.log, os.O_WRONLY | os.O_CREAT | os.O_TRUNC)
    log_handle = msvcrt.get_osfhandle(log_fd)
    kernel32.SetHandleInformation(log_handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)

    startup = STARTUPINFOW()
    startup.cb = ctypes.sizeof(startup)
    startup.dwFlags = STARTF_USESTDHANDLES
    startup.hStdInput = 0
    startup.hStdOutput = log_handle
    startup.hStdError = log_handle
    process = PROCESS_INFORMATION()
    cmdline = subprocess.list2cmdline(cmd)
    ok = kernel32.CreateProcessW(
        cmd[0],
        ctypes.create_unicode_buffer(cmdline),
        None,
        None,
        True,
        CREATE_NO_WINDOW,
        None,
        None,
        ctypes.byref(startup),
        ctypes.byref(process),
    )
    os.close(log_fd)
    if not ok:
        with open(args.log, "a", encoding="utf-8") as handle:
            handle.write(f"CreateProcess failed: {ctypes.get_last_error()}\n")
        return 1

    pid = process.dwProcessId
    with open(args.pid_file, "w", encoding="utf-8") as handle:
        handle.write(str(pid))

    sent = False
    deadline = None
    while True:
        waited = kernel32.WaitForSingleObject(process.hProcess, 100)
        if waited == WAIT_OBJECT_0:
            code = wintypes.DWORD()
            kernel32.GetExitCodeProcess(process.hProcess, ctypes.byref(code))
            return code.value & 0xFF
        if not sent and os.path.exists(args.stop_file):
            sent = True
            deadline = time.time() + 15.0
            subprocess.run(
                [sys.executable, os.path.abspath(__file__), "--send-ctrl-c", str(pid)],
                check=False,
            )
        if sent and deadline is not None and time.time() > deadline:
            kernel32.TerminateProcess(process.hProcess, 99)


if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "--send-ctrl-c":
        sys.exit(send_ctrl_c(int(sys.argv[2])))
    sys.exit(main())
