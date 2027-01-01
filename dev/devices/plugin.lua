-- A fix as people write it for a keyboard of theirs: its A is a B. nix/vkms-test.nix puts it where
-- libinput looks, and dev/devices/test.py presses the key.
libinput:register({ 1 })

libinput:connect("new-evdev-device", function(device)
	if device:name() ~= "poise test odd keyboard" then
		return
	end
	device:connect("evdev-frame", function(_, frame, _)
		for _, event in ipairs(frame) do
			if event.usage == evdev.KEY_A then
				event.usage = evdev.KEY_B
			end
		end
		return frame
	end)
end)
