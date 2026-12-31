# What the image has of its own: the checklist, the report, the menu on a text console and the test
# video. image.nix puts it in.
{
  lib,
  builds,
  fussy ? null,
  tryName,
  mainName,
  runCommand,
  makeWrapper,
  wrapGAppsHook4,
  gobject-introspection,
  gtk4,
  python3,
  shellcheck,
  ffmpeg-headless,
  mpv,
  bash,
  coreutils,
  foot,
  gammastep,
  gnugrep,
  gnutar,
  gzip,
  kbd,
  less,
  libnotify,
  networkmanager,
  pciutils,
  procps,
  systemd,
  util-linux,
  vulkan-tools,
}:
let
  python = python3.withPackages (p: [ p.pygobject3 ]);

  # Made here, so that nobody's film is passed on. A line that moves and a clock that counts frames
  # show a stop, a frame that came twice and a torn one.
  video = runCommand "poise-test-video" { nativeBuildInputs = [ ffmpeg-headless ]; } ''
    mkdir $out
    ffmpeg -f lavfi -i "testsrc2=size=1920x1080:rate=60:duration=20" \
      -vf "drawbox=x='mod(t*480,1920)':y=0:w=12:h=1080:color=white:t=fill" \
      -c:v libx264 -preset slow -crf 20 -pix_fmt yuv420p -g 60 $out/test.mp4
  '';

  path =
    lib.makeBinPath [
      bash
      coreutils
      foot
      gammastep
      gnugrep
      gnutar
      gzip
      kbd
      less
      libnotify
      (mpv.override { youtubeSupport = false; })
      networkmanager
      pciutils
      procps
      systemd
      util-linux
      vulkan-tools
    ]
    + lib.optionalString (fussy != null) ":${lib.getBin fussy}/bin";
in
runCommand "poise-live"
  {
    nativeBuildInputs = [
      makeWrapper
      wrapGAppsHook4
      gobject-introspection
      shellcheck
    ];
    buildInputs = [
      gtk4
      python
      bash
    ];
    dontWrapGApps = true;
  }
  ''
    mkdir -p $out/bin $out/libexec $out/share/poise-live $out/share/applications
    cp ${./checklist.py} $out/libexec/checklist.py
    cp ${./report.py} $out/libexec/report.py
    cp ${./steps.py} $out/libexec/steps.py
    cp ${./actions.py} $out/libexec/actions.py
    ln -s ${video}/test.mp4 $out/share/poise-live/test.mp4
    # Where each build is, for the switch from one to the other.
    ln -s ${builds.try} $out/share/poise-live/try
    ln -s ${builds.main} $out/share/poise-live/main

    shellcheck ${./live-console.sh} ${./live-protect-disks.sh}
    install -m755 ${./live-console.sh} $out/libexec/live-console
    install -m755 ${./live-protect-disks.sh} $out/libexec/live-protect-disks
    patchShebangs --host $out/libexec

    common=(
      --prefix PATH : "$out/bin:${path}"
      --set LIVE_SHARE $out/share/poise-live
      --set LIVE_TRY_NAME ${lib.escapeShellArg tryName}
      --set LIVE_MAIN_NAME ${lib.escapeShellArg mainName}
    )
    for name in console protect-disks; do
      makeWrapper $out/libexec/live-$name $out/bin/live-$name "''${common[@]}"
    done
    gappsWrapperArgsHook
    makeWrapper ${python}/bin/python3 $out/bin/live-checklist "''${common[@]}" \
      "''${gappsWrapperArgs[@]}" --add-flags $out/libexec/checklist.py
    makeWrapper ${python}/bin/python3 $out/bin/live-report "''${common[@]}" \
      --add-flags $out/libexec/report.py
    makeWrapper ${python}/bin/python3 $out/bin/live-do "''${common[@]}" \
      --add-flags $out/libexec/actions.py

    cat > $out/share/applications/poise-checklist.desktop <<END
    [Desktop Entry]
    Type=Application
    Name=Checklist
    Comment=Try Poise, one thing at a time
    Exec=$out/bin/live-checklist
    Icon=poise
    END
    cat > $out/share/applications/poise-wifi.desktop <<END
    [Desktop Entry]
    Type=Application
    Name=Wi-Fi
    Exec=foot nmtui
    Icon=network-wireless
    END
  ''
