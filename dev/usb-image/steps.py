"""The things to try, one page each. The list comes from https://github.com/meros/poise/issues/271.

What nobody has tried on a real card comes first: somebody may stop halfway.

`do` holds buttons: what is on it, and an action of actions.py. The button and the text for fussy, the
repository's test client, are left out where the image does not have it.
"""

STEPS = [
    {
        "id": "screens",
        "title": "Is every screen right?",
        "text": "Look at each screen that is plugged in. Is there a picture on all of them, sharp and in "
        "the right size? This is what Poise uses:",
        "screens": True,
        "do": [],
    },
    {
        "id": "windows",
        "title": "Move the pointer and some windows",
        "text": "Move the pointer around, also into the corners. Then open the windows. Hold the Windows "
        "key and drag one with the mouse, and drag the edge between two of them.\n\n"
        "Look for flicker, a black flash, a pointer that jerks, or an old picture in a window.",
        "fussy": "Awkward apps: small windows come and go by themselves for a while. You need not do "
        "anything, and the report has the result.",
        "do": [("Open three windows", "windows"), ("Close them", "close"), ("Awkward apps", "fussy")],
    },
    {
        "id": "video",
        "title": "Play a video",
        "text": "First in a window: drag it, and put another window over it. Then fullscreen for a "
        "minute. It ends by itself, or press Q.\n\n"
        "The white line should move evenly. Look for flicker, a black flash, colours that change, "
        "or a stop.",
        "do": [("In a window", "video"), ("Fullscreen, one minute", "video-full")],
    },
    {
        "id": "sleep",
        "title": "Screens off, and sleep",
        "text": "The first button turns the screens off for 5 seconds. Do it a few times. Each screen should "
        "come back with its picture.\n\n"
        "The second sends the computer to sleep. Wake it with a key or the power button. Some "
        "computers do not wake up from this, and then what you answered so far is lost. So save the "
        "report first, with the button at the bottom.",
        "do": [("Screens off", "off"), ("Sleep", "sleep")],
    },
    {
        "id": "console",
        "title": "To a text console and back",
        "text": "Press Ctrl+Alt+F2. A black page with a menu appears. Press Ctrl+Alt+F1 to come "
        "back.\n\nIs everything where it was? Are the colours the same?",
        "do": [],
    },
    {
        "id": "colours",
        "title": "Are the colours right?",
        "text": "The test picture has bars from black to white. Black should be really black and white "
        "really white. The darkest bars should just differ, and so should the brightest. If all of it "
        "looks grey, it is washed out.\n\n"
        "Night light makes the screens warmer for 10 seconds. The colour should change once each way, "
        "without a flash.",
        "do": [("Show the test picture", "card"), ("Night light", "night")],
    },
    {
        "id": "tearing",
        "title": "A game that does not wait for the screen",
        "text": "A cube turns, fullscreen, as fast as the graphics card can. Lines across the "
        "picture are fine here. A black screen, a stop or a crash is not. It ends after 30 "
        "seconds.\n\n"
        "This needs Vulkan. If no cube appears, write that in the note.",
        "do": [("Start the cube", "tearing")],
    },
    {
        "id": "modes",
        "title": "Change the mode and turn the picture",
        "text": "The first button uses another refresh rate or size for 10 seconds. The second turns the "
        "picture on its side, then mirrors it. Both go back by themselves. A short black moment is "
        "fine, a screen that stays black is not. Not every graphics card can do both, and then a "
        "message says so.",
        "do": [("Another mode", "mode"), ("Turn the picture", "turn")],
    },
    {
        "id": "plug",
        "title": "Plug a second screen in and out",
        "text": "If you have a second screen, plug it in, wait until it lights up, and pull it out "
        "again. Do it twice. If you have a dock, try it there too.\n\n"
        "No second screen? Choose \"Not tried\".",
        "do": [],
    },
    {
        "id": "switch",
        "title": "Change to the other Poise and back",
        "text": "Two versions of Poise are on this stick. The windows should stay open while one takes "
        "over from the other. The picture may stand still for some seconds.\n\n"
        "It runs now: {running}",
        "do": [("Change to the other one", "other")],
    },
]
