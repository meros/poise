#!/bin/bash
# Runs inside the sandbox: sound with a speaker that is not there, then Poise, then ctl.sh.
pipewire > /tmp/pipewire.log 2>&1 &
sleep .4
wireplumber > /tmp/wireplumber.log 2>&1 &
pipewire -c pipewire-pulse.conf > /tmp/pulse.log 2>&1 &
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=speakers node.description="Speakers" media.class=Audio/Sink object.linger=true audio.position=[FL FR] }' > /dev/null 2>&1
exec poise --offscreen --width 1600 --height 900 "$@" --exec /show/ctl.sh
