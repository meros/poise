"""Takes the devices of a process away and gives them back, as logind does at a console switch.

Runs as root and reads orders from stdin: `take <pid>` or `give <pid>`; answers `ok <what it did>`. It takes
copies of the process's open files, so the process needs no switch for this and any build can be tested.
"""

import ctypes
import fcntl
import os
import sys

EVIOCREVOKE, SET_MASTER, DROP_MASTER = 0x40044591, 0x641E, 0x641F
libc = ctypes.CDLL(None, use_errno=True)


def files(pid):
    """Copies of the open device files of `pid`, by path."""
    process = os.pidfd_open(pid)
    for name in os.listdir(f"/proc/{pid}/fd"):
        try:
            path = os.readlink(f"/proc/{pid}/fd/{name}")
        except FileNotFoundError:
            continue
        if path.startswith(("/dev/input/event", "/dev/dri/card")):
            fd = libc.syscall(438, process, int(name), 0)  # pidfd_getfd
            if fd >= 0:
                yield path, name, fd
    os.close(process)


def main():
    had_master = []
    for line in sys.stdin:
        order, pid = line.split()
        pid, done = int(pid), 0
        if order == "give":
            for fd in had_master:
                fcntl.ioctl(fd, SET_MASTER)
                os.close(fd)
                done += 1
            had_master = []
        else:
            # The input first, as logind has no order either and this one is the harder.
            for path, _, fd in sorted(files(pid), reverse=True):
                try:
                    if path.startswith("/dev/input"):
                        fcntl.ioctl(fd, EVIOCREVOKE, 0)
                    else:
                        fcntl.ioctl(fd, DROP_MASTER)
                        had_master.append(fd)
                        fd = None
                    done += 1
                except OSError:
                    pass
                if fd is not None:
                    os.close(fd)
        print("ok", done, flush=True)


main()
