# The packaged poise-host in a VM: it runs Poise from a profile path, the profile moves to a new
# build as `nix profile upgrade` does, and `poise-host ctl switch` starts the new build while an
# app stays connected. A crash restarts the build that runs, not what the profile names now.
{ pkgs, poise }:
let
  # A second build: the same Poise behind a script that marks its environment.
  poiseNext = pkgs.runCommand "poise-next" { } ''
    mkdir -p $out/bin
    cat > $out/bin/poise <<EOF
    #!${pkgs.runtimeShell}
    export POISE_VM_BUILD=next
    exec ${poise}/bin/poise "\$@"
    EOF
    chmod +x $out/bin/poise
    ln -s ${poise}/bin/poise-host ${poise}/bin/poisectl $out/bin/
  '';
  # Profile generations like the ones `nix profile` makes: a link to a buildEnv each.
  first = pkgs.buildEnv {
    name = "profile-first";
    paths = [ poise ];
  };
  next = pkgs.buildEnv {
    name = "profile-next";
    paths = [ poiseNext ];
  };
  profile = "/home/alice/.nix-profile";
in
pkgs.testers.runNixOSTest {
  name = "poise-host-upgrade";

  nodes.machine = {
    virtualisation.memorySize = 1536;
    environment.systemPackages = [
      poise
      pkgs.jq
      pkgs.wl-clipboard
    ];
    users.users.alice = {
      isNormalUser = true;
      uid = 1000;
      linger = true;
    };
    systemd.tmpfiles.rules = [ "L+ ${profile} - - - - ${first}" ];

    # The host is the packaged one; Poise is named by the profile path, as poise-session would.
    systemd.services.hosted = {
      wantedBy = [ "multi-user.target" ];
      after = [ "user@1000.service" ];
      requires = [ "user@1000.service" ];
      environment.XDG_RUNTIME_DIR = "/run/user/1000";
      serviceConfig = {
        User = "alice";
        ExecStart = "${poise}/bin/poise-host --socket wayland-hosted --probation 1 -- ${profile}/bin/poise --headless --ipc-socket /run/user/1000/ipc.sock";
      };
    };
  };

  testScript = ''
    import json

    # Waits are for conditions; the timeouts only guard against a hang on a busy host.
    def guard(seconds):
        return seconds * 5

    def user(cmd):
        return f"su - alice -c 'XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-hosted {cmd}'"

    def status():
        return json.loads(machine.succeed(user("${poise}/bin/poise-host ctl status")))

    def ready():
        machine.wait_until_succeeds(user("${poise}/bin/poise-host ctl status") + " | jq -e '.ready'", timeout=guard(60))
        return status()

    def poise_build(pid):
        environ = machine.succeed(f"tr '\\0' '\\n' < /proc/{pid}/environ")
        return "next" if "POISE_VM_BUILD=next" in environ else "first"

    machine.wait_for_unit("hosted.service")
    s = ready()
    assert s["command"][0] == "${poise}/bin/poise", s
    assert s["given"][0] == "${profile}/bin/poise", s
    assert poise_build(s["poise_pid"]) == "first", s

    # An app that stays connected: it watches the clipboard for as long as it runs.
    machine.succeed(user("setsid wl-paste --watch cat > /tmp/paste.log 2>&1 < /dev/null &"))
    machine.wait_until_succeeds("pgrep -u alice -x wl-paste", timeout=guard(30))
    app = machine.succeed("pgrep -u alice -x wl-paste").strip()

    with subtest("a switch after a profile upgrade starts the new build"):
        machine.succeed("ln -sfn ${next} ${profile}")
        # Answers once the new build has passed its probation, or fails when the host fell back.
        machine.succeed(user("${poise}/bin/poise-host ctl switch"))
        s = status()
        assert s["command"][0] == "${poiseNext}/bin/poise", s
        assert s["previous"][0] == "${poise}/bin/poise", s
        assert poise_build(s["poise_pid"]) == "next", s
        machine.succeed(f"kill -0 {app}")
        # The app still talks to the session: what it watches reaches it through the new Poise.
        machine.succeed(user("wl-copy after-switch"))
        machine.wait_until_succeeds("grep -q after-switch /tmp/paste.log", timeout=guard(30))

    with subtest("a crash restarts the build that runs, not the profile's"):
        machine.succeed("ln -sfn ${first} ${profile}")
        before = s["poise_pid"]
        machine.succeed(f"kill -KILL {before}")
        machine.wait_until_succeeds(
            user("${poise}/bin/poise-host ctl status") + f" | jq -e '.ready and .poise_pid != {before}'", timeout=guard(60)
        )
        s = status()
        assert s["command"][0] == "${poiseNext}/bin/poise", s
        assert poise_build(s["poise_pid"]) == "next", s
        machine.succeed(f"kill -0 {app}")

    with subtest("back returns to the build before"):
        machine.succeed(user("${poise}/bin/poise-host ctl back"))
        s = status()
        assert s["command"][0] == "${poise}/bin/poise", s
        assert poise_build(s["poise_pid"]) == "first", s
        machine.succeed(f"kill -0 {app}")
  '';
}
