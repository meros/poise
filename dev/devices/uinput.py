"""Input devices made with the kernel's uinput, to play what a real one would say."""

import fcntl
import os
import struct
import time

SYN, KEY, REL, ABS, MSC, SW, LED = 0, 1, 2, 3, 4, 5, 0x11
BTN_LEFT, BTN_RIGHT, BTN_MIDDLE = 0x110, 0x111, 0x112
BTN_TOOL_PEN, BTN_TOOL_FINGER, BTN_TOUCH, BTN_STYLUS = 0x140, 0x145, 0x14A, 0x14B
BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP = 0x14D, 0x14E
ABS_X, ABS_Y, ABS_PRESSURE, ABS_DISTANCE, ABS_TILT_X, ABS_TILT_Y = 0, 1, 0x18, 0x19, 0x1A, 0x1B
MT_SLOT, MT_X, MT_Y, MT_ID = 0x2F, 0x35, 0x36, 0x39
WHEEL, HWHEEL, WHEEL_FINE, HWHEEL_FINE = 8, 6, 0x0B, 0x0C
LID, TABLET_MODE = 0, 1
_SET = {KEY: 0x40045565, REL: 0x40045566, ABS: 0x40045567, MSC: 0x40045568, LED: 0x40045569, SW: 0x4004556D}


class Device:
    """`has` names codes by type; `absolute` is code -> (min, max, units in a millimetre or degree)."""

    def __init__(self, name, product, has, absolute=None, props=()):
        self.name, self.product = f"poise test {name}", product
        self.fd = fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK | os.O_CLOEXEC)
        absolute = absolute or {}
        for kind, codes in {**has, **({ABS: absolute} if absolute else {})}.items():
            fcntl.ioctl(fd, 0x40045564, kind)
            for code in codes:
                fcntl.ioctl(fd, _SET[kind], code)
        for code, (low, high, unit) in absolute.items():
            fcntl.ioctl(fd, 0x401C5504, struct.pack("Hxx6i", code, 0, low, high, 0, 0, unit))
        for prop in props:
            fcntl.ioctl(fd, 0x4004556E, prop)
        fcntl.ioctl(fd, 0x405C5503, struct.pack("4H80sI", 3, 1, product, 1, self.name.encode(), 0))
        fcntl.ioctl(fd, 0x5501)

    def unplug(self):
        fcntl.ioctl(self.fd, 0x5502)
        os.close(self.fd)

    def say(self, *events):
        """One report: (type, code, value) for each change."""
        for kind, code, value in (*events, (SYN, 0, 0)):
            os.write(self.fd, struct.pack("llHHi", 0, 0, kind, code, value))

    def press(self, code, down):
        self.say((KEY, code, int(down)))


def keyboard(name="keyboard", product=1):
    return Device(name, product, {KEY: range(1, 128), LED: range(3)})


def mouse(name="mouse"):
    codes = [0, 1, WHEEL, HWHEEL, WHEEL_FINE, HWHEEL_FINE]
    return Device(name, 2, {KEY: [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE], REL: codes})


def _fingers(wide, high, unit):
    return {ABS_X: (0, wide, unit), ABS_Y: (0, high, unit), MT_SLOT: (0, 4, 0), MT_X: (0, wide, unit),
            MT_Y: (0, high, unit), MT_ID: (0, 65535, 0)}


def touchpad():
    keys = [BTN_LEFT, BTN_TOUCH, BTN_TOOL_FINGER, BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP]
    return Device("touchpad", 3, {KEY: keys}, _fingers(4000, 2400, 40), props=[0, 2])


def touchscreen():
    return Device("touchscreen", 4, {KEY: [BTN_TOUCH]}, _fingers(3000, 2000, 10), props=[1])


def pen():
    absolute = {ABS_X: (0, 20000, 100), ABS_Y: (0, 10000, 100), ABS_PRESSURE: (0, 1000, 0),
                ABS_DISTANCE: (0, 100, 0), ABS_TILT_X: (-60, 60, 57), ABS_TILT_Y: (-60, 60, 57)}
    return Device("pen", 5, {KEY: [BTN_TOOL_PEN, BTN_TOUCH, BTN_STYLUS]}, absolute, props=[1])


def switches():
    return Device("switches", 6, {SW: [LID, TABLET_MODE]})


class Fingers:
    """Fingers on a touchpad or touchscreen, each by its slot."""

    def __init__(self, device, touchpad):
        self.device, self.touchpad, self.down, self.last = device, touchpad, set(), 100

    def _state(self, slot, x, y):
        first = [(ABS, ABS_X, x), (ABS, ABS_Y, y)] if slot == min(self.down) else []
        return [(ABS, MT_X, x), (ABS, MT_Y, y), *first]

    def _count(self):
        n = len(self.down)
        tools = [(KEY, code, int(n == i)) for i, code in
                 enumerate([BTN_TOOL_FINGER, BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP], 1)]
        return [(KEY, BTN_TOUCH, int(n > 0)), *(tools if self.touchpad else [])]

    def put(self, places):
        """Fingers go down, or move: slot -> (x, y)."""
        events = []
        for slot, (x, y) in places.items():
            events.append((ABS, MT_SLOT, slot))
            if slot not in self.down:
                self.down.add(slot)
                self.last += 1
                events.append((ABS, MT_ID, self.last))
            events += self._state(slot, x, y)
        self.device.say(*events, *self._count())

    def lift(self, *slots):
        events = []
        for slot in slots:
            self.down.discard(slot)
            events += [(ABS, MT_SLOT, slot), (ABS, MT_ID, -1)]
        self.device.say(*events, *self._count())

    def slide(self, start, by, steps, every=0.012):
        """From `start` (slot -> place), each finger by its own step `by` (slot -> distance)."""
        self.put(start)
        for i in range(1, steps + 1):
            time.sleep(every)
            self.put({s: (x + by[s][0] * i, y + by[s][1] * i) for s, (x, y) in start.items()})
