# The package, built with whatever nixpkgs it is given: this flake's own, or that of somebody who uses
# the overlay. flake.nix takes the parts for the dev shell and the checks from here too.
{ pkgs, crane }:
let
  # The version is set in Cargo.toml only.
  inherit ((builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package) version;

  craneLib = crane.mkLib pkgs;

  runtimeDeps = with pkgs; [
    wayland
    libxkbcommon
    libinput
    seatd
    systemdLibs
    libgbm
    libglvnd
    mesa
    vulkan-loader
    libdrm
    pixman
    libx11
    libxcursor
    libxi
    libxrandr
  ];

  # XWayland: satellite is started lazily by Poise and launches Xwayland itself.
  satellite = pkgs.xwayland-satellite.overrideAttrs (old: {
    # The version that the patches are for, whatever a nixpkgs has.
    version = "0.8.3";
    src = pkgs.fetchFromGitHub {
      owner = "Supreeeme";
      repo = "xwayland-satellite";
      tag = "v0.8.3";
      hash = "sha256-eFEjCCniMCKeWU0PcZNv+tDYe08SLFPjRplyPY8OFt4=";
    };
    cargoHash = "sha256-gMGFvnbxM3hD5fmkSimaFd87GEf6BXFe/MGjoS6VNVU=";
    # What satellite 0.8.3 lacks. Drop each patch when a release has it.
    # - drain: it can go to sleep on an X11 event that it has already read, and then a new window
    #   does not appear until something else happens.
    # - pair-either-order: it loses a window whose Wayland half arrives before its X11 half. The
    #   window, often a menu, never appears, and clicks go to what is behind it.
    # - noreset: the Xwayland of a satellite that was killed can start over and connect to the
    #   next satellite, whose own Xwayland then waits for ever. No X11 app can start.
    # - scale-size-limits: the smallest and largest size of a new window are not scaled, so a
    #   dialog of a fixed size is twice too large at scale 2.
    # - apps-that-ignore-scale: windows of Wine and Proton are enlarged by the compositor.
    # - maximize-and-minimize: it passes on only fullscreen, so those buttons of an X11 app do
    #   nothing. Goes after apps-that-ignore-scale.
    # - unowned-on-a-layer: an app's own notification opens as a window and takes the focus, or is a
    #   popup of a window that it has nothing to do with. Goes last.
    patches = (old.patches or [ ]) ++ [
      (pkgs.fetchpatch {
        name = "drain-x11-events-before-sleep.patch";
        url = "https://github.com/Supreeeme/xwayland-satellite/commit/779151fdfc034048c770edbfd2818c7a3389bd12.patch";
        hash = "sha256-8OwUWgpqYYMvxzKoJFsuSntW3m2C3tnGhDJr0nNAmLs=";
      })
      ./patches/xwayland-satellite-pair-either-order.patch
      ./patches/xwayland-satellite-noreset.patch
      (pkgs.fetchpatch {
        name = "scale-size-limits-of-new-toplevel.patch";
        url = "https://github.com/Supreeeme/xwayland-satellite/commit/4a247f78506f061cf3296e32aa62884f76ee0b07.patch";
        hash = "sha256-CSqbDy8YmY5Dv7BXCNGObKac4UGlqo0FrgYnF5858U4=";
      })
      ./patches/xwayland-satellite-apps-that-ignore-scale.patch
      ./patches/xwayland-satellite-maximize-and-minimize.patch
      ./patches/xwayland-satellite-unowned-on-a-layer.patch
    ];
  });

  xwaylandDeps = [
    satellite
    pkgs.xwayland
  ];

  nativeBuildDeps = with pkgs; [
    pkg-config
    clang
    mold
    glslang
    rustPlatform.bindgenHook
  ];

  src =
    let
      xmlFilter = path: _type: builtins.match ".*\\.xml$" path != null;
      pngFilter = path: _type: builtins.match ".*\\.png$" path != null;
      ttfFilter = path: _type: builtins.match ".*\\.ttf$" path != null;
      otfFilter = path: _type: builtins.match ".*\\.otf$" path != null;
      # crates/poise-config/src/first_run.conf is part of the program.
      confFilter = path: _type: builtins.match ".*/src/.*\\.conf$" path != null;
      # crates/poise-config/tests/settings_doc.rs compares it with the parser.
      docsFilter = path: _type: builtins.match ".*/docs(/SETTINGS\\.md)?" path != null;
      # All of it: shaders, its licence, and the C files that build.rs tries. Without those it builds,
      # but has less of GBM.
      smithayFilter = path: _type: pkgs.lib.hasPrefix "${toString ../vendor/smithay}/" (toString path);
    in
    pkgs.lib.cleanSourceWith {
      src = ../.;
      filter =
        path: type:
        (xmlFilter path type)
        || (pngFilter path type)
        || (ttfFilter path type)
        || (otfFilter path type)
        || (confFilter path type)
        || (docsFilter path type)
        || (smithayFilter path type)
        || (craneLib.filterCargoSources path type);
    };

  commonArgs = {
    inherit src;
    pname = "poise";
    inherit version;
    strictDeps = true;
    nativeBuildInputs = nativeBuildDeps;
    buildInputs = runtimeDeps;
  };
  # By name, or cargo joins in the features that the test crates ask for, such as the fake card.
  ownPackages = "-p poise-compositor -p poisectl -p poise-host -p poise-portal";
  # Build only the runtime binaries' release dependencies (no dev-deps or test targets).
  releaseCargoArtifacts = craneLib.buildDepsOnly (
    commonArgs
    // {
      doCheck = false;
      cargoExtraArgs = "--locked ${ownPackages} --bin poise --bin poisectl --bin poise-host --bin poise-portal";
      cargoCheckExtraArgs = "";
      cargoBuildExtraArgs = "";
    }
  );
  programs = craneLib.buildPackage (
    commonArgs
    // {
      cargoArtifacts = releaseCargoArtifacts;
      doCheck = false;
      cargoExtraArgs = "${ownPackages} --bin poise --bin poisectl --bin poise-host --bin poise-portal";
    }
  );
  # Reads the vendored crates and builds nothing.
  licences = craneLib.mkCargoDerivation (
    commonArgs
    // {
      cargoArtifacts = null;
      doInstallCargoArtifacts = false;
      pnameSuffix = "-licences";
      nativeBuildInputs = [ pkgs.python3 ];
      buildInputs = [ ];
      # Smithay's is the one that is easily lost: cargo sees it as a crate of our own.
      buildPhaseCargoCommand = ''
        python3 ${../dist/licences.py} > licences.txt
        grep -F "$(grep ^Copyright vendor/smithay/LICENSE.txt)" licences.txt
      '';
      installPhaseCommand = "cp licences.txt $out";
    }
  );
  # The test client (docs/internals/FUSSY.md). Not part of Poise, and it needs no OpenGL.
  fussy = craneLib.buildPackage (
    commonArgs
    // {
      pname = "fussy";
      cargoArtifacts = null;
      doCheck = false;
      cargoExtraArgs = "--locked --package fussy";
      nativeBuildInputs = nativeBuildDeps ++ [
        pkgs.makeWrapper
        pkgs.python3
      ];
      buildInputs = [ pkgs.libxkbcommon ];
      # Services that are made up have a bus of their own.
      postInstall = ''
        wrapProgram $out/bin/fussy --suffix PATH : ${pkgs.lib.makeBinPath [ pkgs.dbus ]}
        install -Dm644 ${../LICENSE} $out/share/licenses/fussy/LICENSE
        install -Dm644 ${../crates/poise-render/assets/fonts/Inter-LICENSE} \
          $out/share/licenses/fussy/Inter-LICENSE
        LICENCES_OF=fussy python3 ${../dist/licences.py} > $out/share/licenses/fussy/third-party.txt
      '';
      meta = {
        description = "Acts as the apps that are hard to please, and says what the compositor answered";
        homepage = "https://github.com/meros/poise/blob/main/docs/internals/FUSSY.md";
        license = pkgs.lib.licenses.mit;
        platforms = pkgs.lib.platforms.linux;
        mainProgram = "fussy";
      };
    }
  );
  # Apart from the programs, so that a change of a session file compiles nothing.
  poise =
    pkgs.runCommand "poise-${version}"
      {
        pname = "poise";
        inherit version;
        nativeBuildInputs = [
          pkgs.makeWrapper
          pkgs.patchelf
        ];
        passthru.providedSessions = [ "poise" ];
        meta = {
          description = "Tiling Wayland compositor that reads sway's config";
          homepage = "https://github.com/meros/poise";
          license = pkgs.lib.licenses.mit;
          changelog = "https://github.com/meros/poise/blob/main/docs/RELEASE_NOTES.md";
          platforms = [
            "x86_64-linux"
            "aarch64-linux"
          ];
          mainProgram = "poise";
        };
      }
      ''
        cp ${../LICENSE} LICENSE
        cp -r ${../dist} dist
        install -D ${../crates/poise-render/assets/fonts/Inter-LICENSE} \
          crates/poise-render/assets/fonts/Inter-LICENSE
        sh dist/install.sh $out ${programs}/bin ${licences}
        patchShebangs --host $out/bin/poise-session

        # lib/ is only read for packages in systemd.packages; share/ is on the user
        # manager's unit path for any Nix profile.
        mkdir -p $out/share/systemd
        ln -s ../../lib/systemd/user $out/share/systemd/user

        # Built together with Poise, it loads libwayland while it runs, as Poise does.
        patchelf --add-rpath "${pkgs.lib.makeLibraryPath [ pkgs.wayland ]}" $out/libexec/poise-portal

        # The wrapper changes Poise's own GL environment; dev/mark-gl-env.sh first records
        # the original values so apps that Poise launches get them back
        # (crates/poise-host/src/child_env.rs).
        wrapProgram $out/bin/poise \
          --run '. ${../dev/mark-gl-env.sh}' \
          --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath runtimeDeps}" \
          --run 'POISE_OWN_MESA=${pkgs.mesa}' \
          --run '. ${./system-gl.sh}' \
          --prefix PATH : "${pkgs.lib.makeBinPath xwaylandDeps}"
      '';
in
{
  inherit
    fussy
    poise
    version
    craneLib
    src
    satellite
    licences
    releaseCargoArtifacts
    runtimeDeps
    nativeBuildDeps
    xwaylandDeps
    ;
}
