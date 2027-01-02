# Poise as a login session, end to end in a VM: greetd runs a session dispatcher that starts
# poise-session when ~/.config/poise/use-poise-session exists and sway otherwise, with
# the startup line Home Manager writes into a sway config.
#
# poise-session runs Poise under poise-host. The test upgrades the user's profile and switches,
# goes back, breaks builds, kills Poise and the host, and checks that an app and every session
# service live on through what they should live through, and that a login never ends without a
# desktop.
#
# Two checks that run side by side: `switch` (one long session under the host, and how it ends) and
# `fallback` (logins without a host that works).
{
  pkgs,
  poise,
  part,
}:
let
  # Builds as `nix profile upgrade` could bring them: the same Poise behind a script.
  build =
    name: script:
    pkgs.buildEnv {
      name = "profile-${name}";
      paths = [
        (pkgs.runCommand "poise-${name}" { } ''
          mkdir -p $out/bin
          cat > $out/bin/poise <<'EOF'
          #!${pkgs.runtimeShell}
          case " $* " in *" --check-config "*) exec ${poise}/bin/poise "$@" ;; esac
          ${script}
          EOF
          chmod +x $out/bin/poise
          ln -s ${poise}/bin/{poise-host,poisectl} $out/bin/
          # A package's script starts the Poise of that package.
          sed "s|:-${poise}/bin/poise}|:-$out/bin/poise}|" ${poise}/bin/poise-session > $out/bin/poise-session
          grep -q "$out/bin/poise}" $out/bin/poise-session
          chmod +x $out/bin/poise-session
          ln -s ${poise}/share ${poise}/lib $out/
        '')
      ];
    };
  first = pkgs.buildEnv {
    name = "profile-first";
    paths = [ poise ];
  };
  next = build "next" ''
    export POISE_VM_BUILD=next
    exec ${poise}/bin/poise "$@"
  '';
  crashes = build "crashes" "kill -SEGV $$";
  hangs = build "hangs" "exec sleep infinity";
  # Works by itself, but not under a host.
  unhosted = build "unhosted" ''
    case " $* " in *" --host-fd "*) kill -SEGV $$ ;; esac
    exec ${poise}/bin/poise "$@"
  '';
  profile = "/home/alice/.nix-profile";

  # Home Manager's `wayland.windowManager.sway.systemd` startup line. Poise runs it too. It stops
  # only sway-session.target, which leaves a pinned graphical-session.target (see `portal` below)
  # up after a sway log-out.
  startupLine = ''exec "${pkgs.dbus}/bin/dbus-update-activation-environment --systemd DISPLAY WAYLAND_DISPLAY SWAYSOCK XDG_CURRENT_DESKTOP XDG_SESSION_TYPE XDG_SESSION_ID; systemctl --user reset-failed && systemctl --user start sway-session.target && swaymsg -mt subscribe '[]' || true && systemctl --user stop sway-session.target"'';

  dispatch = pkgs.writeShellScript "session-dispatch" ''
    if [ -e "$HOME/.config/poise/use-poise-session" ] \
      && command -v poise-session >/dev/null; then
      # A machine busy with other builds starts Poise far slower than a laptop does.
      export POISE_HOST_START_LIMIT="$(cat "$HOME/start-limit" 2>/dev/null || echo 300)"
      # How Vulkan fails in this login, if a subtest asks for it.
      if [ -s "$HOME/vulkan-fail" ]; then
        POISE_VULKAN_FAIL="$(cat "$HOME/vulkan-fail")"
        export POISE_VULKAN_FAIL
      fi
      # A computer without any Vulkan driver.
      [ ! -e "$HOME/no-driver" ] || export VK_DRIVER_FILES=/var/empty/none.json
      exec ${pkgs.systemd}/bin/systemd-cat -t poise-session poise-session
    fi
    exec ${pkgs.systemd}/bin/systemd-cat -t sway sway
  '';

  probe = target: {
    description = "Probe wanted by ${target}";
    partOf = [ target ];
    after = [ target ];
    wantedBy = [ target ];
    serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
  };

  parts = {
    switch = ''
      with subtest("without the flag file the session is sway"):
          session_up(SWAY)
          startup_line_holds()
          machine.fail(f"pgrep -u alice -f '{POISE}'")
          log_out(SWAY)

      with subtest("with the flag file the session is Poise under poise-host, named by the profile"):
          machine.succeed(f"install -d -o alice -g users /home/alice/.config/poise && touch {flag}")
          login()
          session_up(POISE)
          startup_line_holds()
          machine.succeed(user("systemctl --user is-active poise-session.target"))
          assert "XDG_CURRENT_DESKTOP=poise:sway:wlroots" in manager_env()
          s = ready()
          assert s["given"][0] == "${profile}/bin/poise", s
          assert s["command"][0] == "${poise}/bin/poise", s
          assert s["seat"]["active"] and s["seat"]["cards"] == 1, s
          shows_a_picture()
          machine.screenshot("poise")

      app = start_app()
      before = everything()

      with subtest("a switch after a profile upgrade keeps the app and every session service"):
          upgrade("${next}")
          machine.succeed(ctl("switch"))
          s = ready()
          assert "poise-next" in s["command"][0], s
          assert "POISE_VM_BUILD=next" in machine.succeed(f"tr '\\0' '\\n' < /proc/{s['poise_pid']}/environ")
          unharmed(before, app, "a switch")

      with subtest("back returns to the build before"):
          machine.succeed(ctl("back"))
          s = ready()
          assert s["command"][0] == "${poise}/bin/poise", s
          unharmed(before, app, "going back")

      with subtest("the host lets go of a mouse and a card that are unplugged, and takes them again"):
          def holds(cards, inputs, when):
              want = f".active and .cards == {cards} and .inputs == {inputs}"
              machine.wait_until_succeeds(ctl("status") + f" | jq -e '.seat | {want}'", timeout=guard(30))
              # No file of a device that is gone.
              for pid in [status()["host_pid"], status()["poise_pid"]]:
                  files = machine.succeed(f"ls -l /proc/{pid}/fd")
                  assert "(deleted)" not in "".join(l for l in files.splitlines() if " /dev/" in l), f"{when}: {files}"

          def monitor(command):
              reply = machine.send_monitor_command(command)
              assert "Error" not in reply, reply

          inputs = status()["seat"]["inputs"]
          assert inputs > 0
          for round in range(3):
              monitor(f"device_add usb-mouse,id=mouse{round}")
              monitor(f"device_add bochs-display,bus=card-slot,id=card{round}")
              holds(2, inputs + 1, "plugged in")
              if round == 1:
                  # A new Poise of the same build takes both over.
                  upgrade("${first}")
                  machine.succeed(ctl("switch"))
                  ready()
                  holds(2, inputs + 1, "after a switch")
              if round == 2:
                  # The devices go away with the session, as at a sleep, and come back.
                  machine.succeed("chvt 6")
                  machine.wait_until_succeeds(ctl("status") + " | jq -e '.seat.active | not'", timeout=guard(30))
                  machine.succeed("chvt $(loginctl show-session $(loginctl show-user alice -P Display) -P VTNr)")
                  holds(2, inputs + 1, "back from another VT")
              monitor(f"device_del mouse{round}")
              monitor(f"device_del card{round}")
              holds(1, inputs, "unplugged")
          s = ready()
          unharmed(before, app, "unplugging")

      with subtest("the keyboard works after every console switch, however quick"):
          console_switches()
          unharmed(before, app, "the console switches")
          assert ready()["poise_pid"] == s["poise_pid"], "Poise started again"

      with subtest("a killed Poise comes back"):
          machine.succeed(f"kill -KILL {s['poise_pid']}")
          s = ready(s["poise_pid"])
          shows_a_picture()
          unharmed(before, app, "a kill")

      with subtest("a build that crashes or hangs gives way to the one before by itself"):
          for bad, name in [("${crashes}", "crashes"), ("${hangs}", "hangs")]:
              upgrade(bad)
              _, reply = machine.execute(ctl("switch"))
              assert json.loads(reply)["fell_back"], reply
              s = ready()
              assert s["command"][0] == "${poise}/bin/poise", s
              unharmed(before, app, f"a build that {name}")

      with subtest("a build that does not run is refused before anything stops"):
          s = status()
          machine.succeed("ln -sfn /var/empty ${profile}")
          machine.fail(in_session("${poise}/bin/poise-host ctl switch"))
          upgrade("${first}")
          assert status()["poise_pid"] == s["poise_pid"]

      with subtest("a config that breaks during the session does not end it at a crash"):
          machine.succeed("printf 'look = [' > /home/alice/.config/poise/config.toml")
          machine.fail(ctl("switch"))
          machine.succeed(f"kill -KILL {s['poise_pid']}")
          ready(s["poise_pid"])
          unharmed(before, app, "a broken config")
          machine.succeed("rm /home/alice/.config/poise/config.toml")

      with subtest("a host that dies in a running session returns to the greeter"):
          # Later than the time in which poise-session takes it for a host that cannot run.
          machine.wait_until_succeeds(f"test $(ps -o etimes= -p $(pgrep -u alice -f '{HOST}')) -gt 61", timeout=guard(90))
          machine.succeed(f"pkill -KILL -u alice -f '{HOST}'")
          session_down(POISE)

      with subtest("logging out of Poise returns to the greeter and leaves nothing behind"):
          login()
          session_up(POISE)
          ready()
          app = start_app()
          log_out(POISE)
          machine.fail(f"kill -0 {app}")

      with subtest("a sway login after it works, and Poise again after that"):
          machine.succeed(f"rm {flag}")
          login()
          session_up(SWAY)
          startup_line_holds()
          log_out(SWAY)
          machine.succeed(f"touch {flag}")
          login()
          session_up(POISE)
          ready()
          log_out(POISE)
    '';
    fallback = ''
      # The first login of the boot is sway's.
      session_up(SWAY)
      log_out(SWAY)
      machine.succeed(f"install -d -o alice -g users /home/alice/.config/poise && touch {flag}")

      def plain_poise(why):
          session_up(POISE)
          startup_line_holds()
          shows_a_picture()
          machine.fail(f"pgrep -u alice -f '{HOST}'")
          machine.succeed(f"journalctl -t poise-session -b | grep -F '{why}'")
          log_out(POISE)
          # Each subtest looks for its own line.
          machine.succeed("journalctl --rotate && journalctl --vacuum-time=1s")

      with subtest("a Poise that crashes under the host runs without it"):
          upgrade("${unhosted}")
          login()
          plain_poise("poise-host ended with status 3; starting Poise without it")

      with subtest("a host that cannot start is left out"):
          # It cannot make its control socket.
          upgrade("${first}")
          machine.succeed(user("mkdir -p /run/user/1000/wayland-1.host/in-the-way"))
          login()
          plain_poise("poise-host ended with status 2; starting Poise without it")
          machine.succeed("rm -r /run/user/1000/wayland-1.host")

      with subtest("a host that dies at the start is left out"):
          login()
          machine.wait_until_succeeds(f"pkill -KILL -u alice -f '{HOST}'", timeout=guard(60))
          plain_poise("poise-host ended with status 137; starting Poise without it")

      # `auto` starts with Vulkan. A driver that hangs or crashes says nothing, so what the last
      # start wrote down must bring the next one up with Vulkan on the processor.
      def ends_in_software(how):
          # Without a GPU it is that from the start. The late crash must have come twice.
          why = {"crash": "drew no picture", "hang": "drew no picture", "crash-late": "twice"}[how.split(",")[0]]
          machine.wait_until_succeeds(
              user(dump) + f" | jq -e '.backend.renderer | .active == \"vulkan\" and .software and (.asked_for == \"software\" or (.why_not // \"\" | contains(\"{why}\")))'", timeout=guard(60)
          )
          session_up(POISE)
          shows_a_picture()
          pid = machine.succeed(f"pgrep -u alice -f '{POISE}'").split()
          # Longer than the late crash takes: no loop.
          machine.sleep(15)
          assert machine.succeed(f"pgrep -u alice -f '{POISE}'").split() == pid, f"{how}: Poise started again"
          shows_a_picture()
          renderer = json.loads(machine.succeed(user(dump)))["backend"]["renderer"]
          assert renderer["active"] == "vulkan" and renderer["software"], (how, renderer)
          print(f"{how}: {renderer}")
          return renderer

      for how in ["crash", "hang", "crash-late"]:
          with subtest(f"a login whose Vulkan fails with '{how}' ends in software, and so does the next"):
              machine.succeed("rm -f /home/alice/.local/state/poise/vulkan-*.json")
              machine.succeed(f"echo {how} > /home/alice/vulkan-fail")
              if how == "hang":
                  machine.succeed("echo 30 > /home/alice/start-limit")
              login()
              ends_in_software(how)
              log_out(POISE)
              login()
              renderer = ends_in_software(f"{how}, next login")
              # Asked for `auto` again, and refused by what the last start wrote down.
              assert renderer["asked_for"] == "auto" and renderer["why_not"], renderer
              log_out(POISE)
              machine.succeed("rm -f /home/alice/start-limit /home/alice/vulkan-fail")

      with subtest("without any Vulkan driver the greeter comes back, and the log says why"):
          machine.succeed("touch /home/alice/no-driver")
          login()
          machine.wait_until_succeeds("journalctl -t poise-session -b | grep -F 'nothing can draw the screens'", timeout=guard(60))
          session_down(POISE)
          machine.succeed("rm /home/alice/no-driver")

      with subtest("the opt-out file keeps the host out"):
          machine.succeed(f"touch {no_host}")
          login()
          plain_poise("running Poise without poise-host, as asked")

      with subtest("without the host the keyboard works after every console switch too"):
          login()
          session_up(POISE)
          console_switches()

      with subtest("without the host a Poise that dies returns to the greeter"):
          login()
          session_up(POISE)
          machine.succeed(f"pkill -KILL -u alice -f '{POISE}'")
          session_down(POISE)
          machine.succeed(f"rm {no_host}")

      with subtest("a terminated session script ends Poise and the session"):
          login()
          session_up(POISE)
          machine.succeed("pkill -TERM -u alice -f 'bin/poise-session$'")
          machine.wait_until_fails(f"pgrep -u alice -f '{POISE}'", timeout=guard(30))
          session_down(POISE)

      with subtest("removing the flag file restores sway"):
          machine.succeed(f"rm {flag}")
          login()
          session_up(SWAY)
          machine.fail(f"pgrep -u alice -f '{POISE}'")
          assert "XDG_CURRENT_DESKTOP=sway" in manager_env()
          log_out(SWAY)
    '';
  };
in
pkgs.testers.runNixOSTest {
  name = "poise-login-${part}";

  nodes.machine = {
    virtualisation.memorySize = 2048;
    # The root port is a slot for the card that is plugged in while the session runs.
    virtualisation.qemu.options = [
      "-vga none -device virtio-gpu-pci"
      "-device pcie-root-port,id=card-slot,chassis=1,mem-reserve=64M,pref64-reserve=64M"
    ];
    hardware.graphics.enable = true;
    programs.sway.enable = true;
    # Poise comes from the user's profile only, as after `nix profile install`.
    environment.systemPackages = [
      pkgs.jq
      pkgs.wl-clipboard
    ];

    users.users.alice = {
      isNormalUser = true;
      uid = 1000;
    };
    # logind stops a user's manager 10 s after their last session ends. Keep it, so the checks
    # after a log-out can still ask it, however slow the host is.
    services.logind.settings.Login.UserStopDelaySec = "infinity";
    # A card that is plugged in cannot be opened for a moment after Poise hears of it, as when the
    # kernel announces it too early: udev runs this before it tells anyone.
    services.udev.extraRules = ''
      ACTION=="add", SUBSYSTEM=="drm", KERNEL=="card1", RUN+="${pkgs.writeShellScript "card-too-early" ''
        ${pkgs.coreutils}/bin/mv /dev/dri/card1 /dev/dri/not-yet
        ${pkgs.systemd}/bin/systemd-run --no-block ${pkgs.bash}/bin/sh -c \
          '${pkgs.coreutils}/bin/sleep 0.3; ${pkgs.coreutils}/bin/mv /dev/dri/not-yet /dev/dri/card1'
      ''}"
    '';
    systemd.tmpfiles.rules = [
      "d /home/alice/.config 0755 alice users"
      "d /home/alice/.config/sway 0755 alice users"
      "L+ ${profile} - - - - ${first}"
      "L+ /home/alice/.config/sway/config - - - - ${pkgs.writeText "sway-config" ''
        bindsym Mod4+1 workspace number 1
        bindsym F9 exec touch /tmp/typed
        ${startupLine}
      ''}"
    ];

    systemd.user.targets.sway-session = {
      bindsTo = [ "graphical-session.target" ];
      wants = [ "graphical-session-pre.target" ];
      after = [ "graphical-session-pre.target" ];
    };
    systemd.user.services.probe-sway = probe "sway-session.target";
    systemd.user.services.probe-graphical = probe "graphical-session.target";
    # Like xdg-desktop-portal.service: `Requisite=` on graphical-session.target, which keeps that
    # StopWhenUnneeded target up for as long as it runs. Only an explicit stop ends the target, and
    # with it the PartOf services that hold the old login's XDG_SESSION_ID (a polkit agent).
    systemd.user.services.portal = {
      description = "Pins graphical-session.target like xdg-desktop-portal";
      partOf = [ "graphical-session.target" ];
      requisite = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      wantedBy = [ "graphical-session.target" ];
      serviceConfig.ExecStart = "${pkgs.coreutils}/bin/sleep infinity";
    };
    # Records the XDG_SESSION_ID it started with, as a polkit agent reads it to register.
    systemd.user.services.probe-session-id = {
      description = "Records the login session a graphical-session.target service sees";
      partOf = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      wantedBy = [ "graphical-session.target" ];
      script = ''
        echo "$XDG_SESSION_ID" > "$XDG_RUNTIME_DIR/probe-session-id"
        exec ${pkgs.coreutils}/bin/sleep infinity
      '';
    };

    # initial_session logs alice in once per boot; afterwards greetd shows the greeter.
    services.greetd = {
      enable = true;
      settings.initial_session = {
        command = "${dispatch}";
        user = "alice";
      };
      settings.default_session = {
        command = "${pkgs.writeShellScript "fake-greeter" "exec sleep infinity"}";
        user = "greeter";
      };
    };
  };

  testScript = ''
    import json

    flag = "/home/alice/.config/poise/use-poise-session"
    no_host = "/home/alice/.config/poise/no-host"

    # Every wait below waits for a condition; its timeout only guards against a hang. The VM
    # boots and logs in far slower when `nix flake check` shares the host with other builds,
    # so the guards are generous: a healthy run never comes near them.
    def guard(seconds):
        return seconds * 5

    def user(cmd):
        return f"su - alice -c 'XDG_RUNTIME_DIR=/run/user/1000 {cmd}'"

    def login():
        machine.succeed("systemctl stop greetd; rm -f /run/greetd.run; systemctl start greetd")

    def manager_env():
        return machine.succeed(user("systemctl --user show-environment"))

    SESSION_UNITS = ["sway-session.target", "probe-sway.service", "probe-graphical.service", "portal.service", "probe-session-id.service"]

    def session_up(compositor):
        for unit in SESSION_UNITS:
            machine.wait_until_succeeds(user(f"systemctl --user is-active {unit}"), timeout=guard(120))
        machine.succeed(f"pgrep -u alice -f '{compositor}'")
        env = manager_env()
        assert "WAYLAND_DISPLAY=" in env and "SWAYSOCK=" in env, env
        assert "XDG_SESSION_ID=" in env, env
        # Session services started for this login, not left over from the one before.
        session = machine.succeed("loginctl show-user alice -P Display").strip()
        assert f"XDG_SESSION_ID={session}\n" in env, (session, env)
        # The probe writes the file right after it starts; a stale one names the login before.
        status, _ = machine.execute(f"timeout {guard(10)} sh -c 'until grep -qx {session} /run/user/1000/probe-session-id; do sleep 1; done'")
        seen = machine.succeed("cat /run/user/1000/probe-session-id").strip()
        assert status == 0, f"a graphical-session.target service runs with session {seen!r}, the login is {session!r}"

    # The startup line ends the session once `swaymsg -mt subscribe '[]'` exits. swaymsg waits
    # SWAYMSG_TIMEOUT for the reply to its subscribe, then for events until the compositor exits.
    # Still running when SWAYMSG_TIMEOUT has passed on its own clock, it had its reply in time, so
    # the session outlives the startup line however slow the host is.
    SWAYMSG = "pgrep -u alice -x swaymsg"
    SWAYMSG_TIMEOUT = 3

    def startup_line_holds():
        machine.wait_until_succeeds(
            f"{SWAYMSG} || ! " + user("systemctl --user is-active -q sway-session.target"), timeout=guard(30)
        )
        while True:
            status, age = machine.execute(f"ps -o etimes= -p $({SWAYMSG})")
            assert status == 0, "swaymsg -mt subscribe has exited, so the startup line ended the session"
            if int(age) > SWAYMSG_TIMEOUT + 1:
                break
            machine.sleep(1)
        for unit in ["sway-session.target", "probe-sway.service"]:
            machine.succeed(user(f"systemctl --user is-active {unit}"))

    dump = "SWAYSOCK=$(ls -t /run/user/1000/sway-ipc.*.sock | head -n 1) timeout 5 poisectl debug dump"

    def shows_a_picture():
        # Poise can run well and leave the screen black: the kernel must have taken its frames.
        machine.wait_until_succeeds(
            user(dump) + " | jq -e '[.backend.gpus[].outputs[]] | length > 0 and all(.lit and .stats.frames_presented > 0)'", timeout=guard(30)
        )

    def session_down(compositor):
        machine.wait_until_succeeds("pgrep -u greeter sleep", timeout=guard(30))
        units = ["sway-session.target", "probe-sway.service"]
        # Poise stops graphical-session.target and its services. Home Manager's sway line does not,
        # and `portal` keeps it up: poise-session stops it at the next login (session_up checks that).
        if compositor != SWAY:
            units += ["poise-session.target", "graphical-session.target", "probe-graphical.service", "portal.service", "probe-session-id.service"]
        for unit in units:
            # Ask for the state: a failing `is-active` could also mean there is no manager to ask.
            machine.wait_until_succeeds(
                user(f"systemctl --user show -P ActiveState {unit}") + " | grep -qx inactive", timeout=guard(30)
            )
        if compositor != SWAY:
            machine.fail("pgrep -u alice -f 'poise.* --drm'")
            machine.fail(f"pgrep -u alice -f '{HOST}'")
            env = manager_env()
            assert "WAYLAND_DISPLAY=" not in env and "SWAYSOCK=" not in env, env

    def log_out(compositor):
        sock = [l for l in manager_env().splitlines() if l.startswith("SWAYSOCK=")][0]
        # sway closes the socket before it replies, so swaymsg's status says nothing.
        machine.execute(user(f"{sock} swaymsg exit"))
        machine.wait_until_fails(f"pgrep -u alice -f '{compositor}'", timeout=guard(30))
        session_down(compositor)

    def typed(when):
        # A real key, through the kernel and logind, runs the binding for F9.
        machine.succeed("rm -f /tmp/typed")
        for _ in range(guard(20)):
            machine.send_key("f9")
            if machine.execute("timeout 1 sh -c 'until test -e /tmp/typed; do sleep 0.05; done'")[0] == 0:
                return
        raise Exception(f"{when}: no key reaches Poise")

    def console_switches():
        """Away and back, with the real logind. When our console is in front again before logind looks, it
        takes the devices and says nothing."""
        vt = machine.succeed("loginctl show-session $(loginctl show-user alice -P Display) -P VTNr").strip()
        typed("before any switch")
        once = lambda away: f"chvt 6; sleep {away}; chvt {vt}"
        for away in [0, 0, 0, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.3, 1]:
            machine.succeed(once(away))
            typed(f"after {away} s on another console")
        machine.succeed("; ".join([once(0)] * 5))
        typed("after five switches in a row")

    # ---- Under poise-host --------------------------------------------------------------------

    def in_session(cmd):
        # As from a terminal in the session.
        display = [l for l in manager_env().splitlines() if l.startswith("WAYLAND_DISPLAY=")][0]
        return user(f"{display} {cmd}")

    def ctl(args):
        return in_session(f"poise-host ctl {args}")

    def status():
        return json.loads(machine.succeed(ctl("status")))

    def ready(not_pid=0):
        machine.wait_until_succeeds(ctl("status") + f" | jq -e '.ready and .poise_pid != {not_pid}'", timeout=guard(60))
        return status()

    def upgrade(profile):
        # What `nix profile upgrade` does: the profile link moves to a new generation.
        machine.succeed(f"ln -sfn {profile} ${profile}")

    def start_app():
        # Stays connected to Wayland, and shows by its log that it still talks to the session.
        machine.succeed("rm -f /tmp/paste.log")
        machine.succeed(in_session("setsid wl-paste --watch cat > /tmp/paste.log 2>&1 < /dev/null &"))
        machine.wait_until_succeeds("pgrep -u alice -x wl-paste", timeout=guard(30))
        return machine.succeed("pgrep -u alice -x wl-paste").strip()

    def everything():
        # What a switch must not touch: who runs, since when, and in which environment.
        units = {
            u: machine.succeed(user(f"systemctl --user show -P ActiveState -P MainPID -P InvocationID {u}"))
            for u in SESSION_UNITS + ["poise-session.target", "graphical-session.target"]
        }
        assert all("active" in v.split() for v in units.values()), units
        env = sorted(l for l in manager_env().splitlines())
        return units, env, machine.succeed(SWAYMSG).strip(), machine.succeed(f"pgrep -u alice -f '{HOST}'").strip()

    def unharmed(before, app, how):
        startup_line_holds()
        after = everything()
        assert after == before, f"{how} changed the session:\n{before}\n{after}"
        machine.succeed(f"kill -0 {app}")
        text = how.replace(" ", "-")
        machine.succeed(in_session(f"wl-copy {text}"))
        machine.wait_until_succeeds(f"grep -q {text} /tmp/paste.log", timeout=guard(30))

    SWAY = "bin/sway( |$)"
    # The compositor itself: poise-host has the same words in its command line.
    POISE = "^[^ ]*poise(-wrapped)? .*--drm"
    HOST = "poise-host --seat"

    machine.wait_for_unit("multi-user.target")
  ''
  + parts.${part};
}
