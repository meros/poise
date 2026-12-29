{
  description = "Poise: a tiling Wayland compositor that reads sway's config and keeps apps open over a new version";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    { self, nixpkgs, crane }:
    let
      forAllSystems = nixpkgs.lib.genAttrs [
        "x86_64-linux"
        "aarch64-linux"
      ];

      pkgsFor = system: nixpkgs.legacyPackages.${system};

      # The version is set in Cargo.toml only.
      inherit ((builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package) version;

      runtimeDepsFor =
        pkgs: with pkgs; [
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
      satelliteFor =
        pkgs:
        pkgs.xwayland-satellite.overrideAttrs (old: {
          # Three faults in satellite 0.8.3. Drop each patch when a release has its fix.
          # - drain: it can go to sleep on an X11 event that it has already read, and then a new window
          #   does not appear until something else happens.
          # - pair-either-order: it loses a window whose Wayland half arrives before its X11 half. The
          #   window, often a menu, never appears, and clicks go to what is behind it.
          # - noreset: the Xwayland of a satellite that was killed can start over and connect to the
          #   next satellite, whose own Xwayland then waits for ever. No X11 app can start.
          patches = (old.patches or [ ]) ++ [
            (pkgs.fetchpatch {
              name = "drain-x11-events-before-sleep.patch";
              url = "https://github.com/Supreeeme/xwayland-satellite/commit/779151fdfc034048c770edbfd2818c7a3389bd12.patch";
              hash = "sha256-8OwUWgpqYYMvxzKoJFsuSntW3m2C3tnGhDJr0nNAmLs=";
            })
            ./nix/patches/xwayland-satellite-pair-either-order.patch
            ./nix/patches/xwayland-satellite-noreset.patch
          ];
        });

      xwaylandDepsFor = pkgs: [
        (satelliteFor pkgs)
        pkgs.xwayland
      ];

      nativeBuildDepsFor =
        pkgs: with pkgs; [
          pkg-config
          clang
          mold
          glslang
          rustPlatform.bindgenHook
        ];

      sourceFor =
        pkgs: craneLib:
        let
          xmlFilter = path: _type: builtins.match ".*\\.xml$" path != null;
          pngFilter = path: _type: builtins.match ".*\\.png$" path != null;
          ttfFilter = path: _type: builtins.match ".*\\.ttf$" path != null;
          otfFilter = path: _type: builtins.match ".*\\.otf$" path != null;
          # crates/poise-config/src/first_run.conf is part of the program.
          confFilter = path: _type: builtins.match ".*/src/.*\\.conf$" path != null;
          # crates/poise-config/tests/settings_doc.rs compares it with the parser.
          docsFilter = path: _type: builtins.match ".*/docs(/SETTINGS\\.md)?" path != null;
        in
        pkgs.lib.cleanSourceWith {
          src = ./.;
          filter =
            path: type:
            (xmlFilter path type)
            || (pngFilter path type)
            || (ttfFilter path type)
            || (otfFilter path type)
            || (confFilter path type)
            || (docsFilter path type)
            || (craneLib.filterCargoSources path type);
        };
    in
    {
      overlays.default = final: prev: {
        poise = self.packages.${final.stdenv.hostPlatform.system}.poise;
      };

      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          craneLib = crane.mkLib pkgs;
          src = sourceFor pkgs craneLib;
          commonArgs = {
            inherit src;
            pname = "poise";
            inherit version;
            strictDeps = true;
            nativeBuildInputs = nativeBuildDepsFor pkgs;
            buildInputs = runtimeDepsFor pkgs;
          };
          # Build only the runtime binaries' release dependencies (no dev-deps or test targets).
          releaseCargoArtifacts = craneLib.buildDepsOnly (
            commonArgs
            // {
              doCheck = false;
              cargoExtraArgs = "--locked --bin poise --bin poisectl --bin poise-host --bin poise-portal";
              cargoCheckExtraArgs = "";
              cargoBuildExtraArgs = "";
            }
          );
          programs = craneLib.buildPackage (
            commonArgs
            // {
              cargoArtifacts = releaseCargoArtifacts;
              doCheck = false;
              cargoExtraArgs = "--bin poise --bin poisectl --bin poise-host --bin poise-portal";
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
              buildPhaseCargoCommand = "python3 ${./dist/licences.py} > licences.txt";
              installPhaseCommand = "cp licences.txt $out";
            }
          );
          # Apart from the programs, so that a change of a session file compiles nothing.
          poisePkg =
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
                  platforms = pkgs.lib.platforms.linux;
                  mainProgram = "poise";
                };
              }
              ''
                cp ${./LICENSE} LICENSE
                cp -r ${./dist} dist
                install -D ${./crates/poise-render/assets/fonts/Inter-LICENSE} \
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
                  --run '. ${./dev/mark-gl-env.sh}' \
                  --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath (runtimeDepsFor pkgs)}" \
                  --run 'POISE_OWN_MESA=${pkgs.mesa}' \
                  --run '. ${./nix/system-gl.sh}' \
                  --prefix PATH : "${pkgs.lib.makeBinPath (xwaylandDepsFor pkgs)}"
              '';
        in
        {
          default = poisePkg;
          poise = poisePkg;
          # By themselves, so that .github/workflows can keep them.
          xwayland-satellite = satelliteFor pkgs;
          release-dependencies = releaseCargoArtifacts;
          # dev/vkms-vm.sh runs it: it needs a build from outside, so it is not among `checks`.
          vkms-test = import ./nix/vkms-test.nix {
            inherit pkgs;
            module = self.nixosModules.vkms;
          };
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          runtimeDeps = runtimeDepsFor pkgs;
          # The sccache server outlives the shell that starts it and keeps that shell's TMPDIR.
          # nix-direnv deletes that folder right after the shellHook, and then every build fails
          # with "Failed to create temp dir". Cargo can start the server too (RUSTC_WRAPPER), so
          # give every sccache call a TMPDIR that lasts, not only the one in the shellHook.
          sccache = pkgs.writeShellScriptBin "sccache" ''
            TMPDIR=/tmp exec ${pkgs.lib.getExe pkgs.sccache} "$@"
          '';
          forPeople = [
            sccache
            pkgs.rust-analyzer
          ];
        in
        rec {
          # What the checks on GitHub use (.github/workflows/): the default shell without what only
          # helps a person, and with Mesa's software Vulkan, since a runner has no graphics card.
          ci = default.overrideAttrs (old: {
            nativeBuildInputs = pkgs.lib.subtractLists forPeople old.nativeBuildInputs;
            VK_DRIVER_FILES = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.uname.processor}.json";
            RUSTC_WRAPPER = "";
            shellHook = "";
          });

          default = pkgs.mkShell {
            nativeBuildInputs =
              (nativeBuildDepsFor pkgs)
              ++ forPeople
              ++ (with pkgs; [
                cargo
                rustc
                clippy
                rustfmt
                cargo-nextest
                # The tests of poise-portal have a bus of their own.
                dbus
                just
                python3
                wayland-protocols
              ])
              ++ (xwaylandDepsFor pkgs);

            buildInputs = runtimeDeps;

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeDeps;
            __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
            # The tests run Vulkan with this layer on (crates/poise-render/tests/support/mirror.rs).
            VK_ADD_LAYER_PATH = "${pkgs.vulkan-validation-layers}/share/vulkan/explicit_layer.d";
            # Both are for Poise itself; empty markers make it drop them for apps it launches
            # (crates/poise-host/src/child_env.rs).
            POISE_ORIG_LD_LIBRARY_PATH = "";
            POISE_ORIG___EGL_VENDOR_LIBRARY_FILENAMES = "";

            # Share compiled dependencies (including Smithay) across git worktrees via sccache.
            # Poise's own crates are not shared: the key holds the worktree's path (dev/gate.sh).
            # A running server keeps its old size until it is restarted.
            # Set in devShell only (not .cargo/config.toml) so offline Nix sandbox builds stay clean.
            RUSTC_WRAPPER = "sccache";
            SCCACHE_CACHE_SIZE = "60G";

            shellHook = ''
              # Start sccache detached from stdio so direnv / command substitutions never hang
              # waiting on inherited pipe file descriptors.
              if [ "''${RUSTC_WRAPPER:-}" = "sccache" ] && command -v sccache >/dev/null 2>&1; then
                sccache --start-server </dev/null >/dev/null 2>&1 || true
              fi
            '';
          };
        }
      );

      # programs.poise.enable: the login session and what it needs (docs/INSTALL.md).
      nixosModules.default = self.nixosModules.poise;
      nixosModules.poise =
        { lib, pkgs, ... }:
        {
          imports = [ ./nix/module.nix ];
          programs.poise.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.poise;
        };

      # A vkms card on its own seat for dev/run-vkms.sh (see docs/internals/TESTING.md).
      nixosModules.vkms = ./nix/vkms.nix;

      # The package, sessions in VMs, and what compiles nothing. Clippy and the tests are not here:
      # they run in the dev shell, on GitHub (.github/workflows/checks.yml) and with `just`, and a
      # second build of every crate in the sandbox would find nothing more.
      checks = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          craneLib = crane.mkLib pkgs;
          src = sourceFor pkgs craneLib;
        in
        {
          build = self.packages.${system}.poise;

          # greetd + dispatcher + flag file + poise-session in a VM (needs KVM).
          login-session = import ./nix/login-session-test.nix {
            inherit pkgs;
            inherit (self.packages.${system}) poise;
            part = "switch";
          };
          # The same machine, when poise-host cannot be used.
          login-fallback = import ./nix/login-session-test.nix {
            inherit pkgs;
            inherit (self.packages.${system}) poise;
            part = "fallback";
          };

          # A newcomer who follows docs/INSTALL.md on NixOS (needs KVM).
          install = import ./nix/install-test.nix {
            inherit pkgs;
            module = self.nixosModules.default;
          };

          # The packaged poise-host switches to a Poise from an upgraded profile and keeps an app
          # (needs KVM).
          host-upgrade = import ./nix/host-upgrade-test.nix {
            inherit pkgs;
            inherit (self.packages.${system}) poise;
          };

          # The NixOS module beside GNOME, Plasma, sway and others. Evaluates, and builds nothing.
          module = import ./nix/module-test.nix {
            inherit nixpkgs system;
            module = self.nixosModules.default;
          };

          # Which graphics drivers the package's `poise` uses on NixOS.
          system-gl =
            pkgs.runCommand "poise-system-gl" { nativeBuildInputs = [ pkgs.shellcheck ]; }
              ''
                cp ${./nix/system-gl.sh} system-gl.sh
                cp ${./nix/test-system-gl.sh} test-system-gl.sh
                shellcheck --shell=sh --severity=warning --exclude=SC2034 system-gl.sh test-system-gl.sh
                sh test-system-gl.sh | tee $out
              '';

          # The vkms NixOS module evaluates, and its setup script passes shellcheck.
          vkms-module =
            (nixpkgs.lib.nixosSystem {
              inherit system;
              modules = [
                self.nixosModules.vkms
                {
                  services.poise-vkms = {
                    enable = true;
                    owner = "nobody";
                  };
                  boot.loader.grub.enable = false;
                  fileSystems."/" = {
                    device = "none";
                    fsType = "tmpfs";
                  };
                  system.stateVersion = "25.11";
                }
              ];
            }).config.systemd.units."poise-vkms.service".unit;

          fmt = craneLib.cargoFmt {
            inherit src;
            pname = "poise";
            inherit version;
          };

          # Reads only the workspace's own manifests, so it needs neither vendored crates nor network.
          crate-deps =
            pkgs.runCommand "poise-crate-deps"
              {
                nativeBuildInputs = [
                  pkgs.cargo
                  pkgs.python3
                ];
              }
              ''
                export CARGO_HOME=$(mktemp -d)
                cargo metadata --no-deps --offline --format-version 1 \
                  --manifest-path ${src}/Cargo.toml > metadata.json
                cp ${./dev/check-crate-deps.py} check-crate-deps.py
                cp ${./dev/test-check-crate-deps.py} test-check-crate-deps.py
                python3 test-check-crate-deps.py
                python3 check-crate-deps.py --metadata metadata.json \
                  --allowlist ${./dev/crate-deps-allowlist.txt} --wm ${./crates/poise-wm/src}
                mkdir tree
                ln -s ${./docs} tree/docs
                ln -s ${./crates} tree/crates
                python3 ${./dev/check-files.py} tree
                touch $out
              '';

          # A developer tool: which commit dev/live/ installs by itself, and when.
          auto-live =
            pkgs.runCommand "poise-auto-live"
              {
                nativeBuildInputs = with pkgs; [
                  git
                  jq
                  python3
                  shellcheck
                  util-linux
                ];
              }
              ''
                cp ${./dev/live}/* .
                shellcheck auto-live.sh live.sh
                python3 test-auto-live.py
                touch $out
              '';

          # Resolves the dependencies' features, so it needs the vendored crates, but builds nothing.
          bench-features = craneLib.mkCargoDerivation (
            {
              inherit src version;
              pname = "poise";
              strictDeps = true;
              cargoArtifacts = null;
              doInstallCargoArtifacts = false;
              pnameSuffix = "-bench-features";
              nativeBuildInputs = [ pkgs.python3 ];
              buildPhaseCargoCommand = "python3 ${./dev/check-bench-features.py}";
              installPhaseCommand = "touch $out";
            }
          );

          # Real nixpkgs clients (wayland-info, wl-clipboard, swaymsg) against a headless Poise.
          desktop-compat-smoke =
            pkgs.runCommand "poise-desktop-compat-smoke"
              {
                nativeBuildInputs = [
                  self.packages.${system}.poise
                  pkgs.wayland-utils
                  pkgs.wl-clipboard
                  pkgs.sway
                  pkgs.jq
                ];
              }
              ''
                export HOME=$(mktemp -d)
                export XDG_RUNTIME_DIR=$(mktemp -d)
                export WAYLAND_DISPLAY=poise-smoke
                export SWAYSOCK=$XDG_RUNTIME_DIR/sway.sock
                poise --headless --socket "$WAYLAND_DISPLAY" --ipc-socket "$SWAYSOCK" > poise.log 2>&1 &
                poise_pid=$!
                trap 'kill $poise_pid 2>/dev/null || true' EXIT
                for _ in $(seq 200); do
                  [ -S "$SWAYSOCK" ] && [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && break
                  sleep 0.05
                done

                wayland-info > globals.txt
                for g in zwlr_foreign_toplevel_manager_v1 wp_presentation wp_tearing_control_manager_v1 \
                         wp_content_type_manager_v1 wp_color_manager_v1 zwlr_data_control_manager_v1 ext_data_control_manager_v1 \
                         wp_security_context_manager_v1 xdg_wm_dialog_v1 \
                         zwlr_layer_shell_v1 ext_session_lock_manager_v1 ext_idle_notifier_v1; do
                  grep -q "'$g'" globals.txt || { echo "missing global $g"; cat globals.txt poise.log; exit 1; }
                done

                # wl-copy serves the selection in the background; wl-paste reads it (data-control path).
                printf 'hello from poise' | wl-copy
                test "$(timeout 10 wl-paste --no-newline)" = "hello from poise"

                swaymsg -t get_version | jq -e '.major >= 0' > /dev/null
                swaymsg -t get_inputs \
                  | jq -e '[.[] | select(.type == "keyboard")][0].xkb_layout_names[0] == "English (US)"' > /dev/null
                swaymsg -t get_tree | jq -e '.nodes[] | select(.name != "__i3") | .nodes[0].num == 1' > /dev/null
                # The wrapper's LD_LIBRARY_PATH must not reach launched apps: gone when it was unset,
                # back to the caller's value when it was set.
                dump_child_env() {
                  swaymsg "exec env > $1.tmp && mv $1.tmp $1" > /dev/null
                  for _ in $(seq 200); do [ -e "$1" ] && return; sleep 0.05; done
                  echo "exec'd env never ran"; cat poise.log; exit 1
                }
                dump_child_env "$PWD/env-unset"
                if grep -E '^(LD_LIBRARY_PATH|POISE_ORIG_)' env-unset; then exit 1; fi
                swaymsg workspace 2 > /dev/null
                swaymsg -t get_workspaces | jq -e 'map(select(.focused))[0].name == "2"' > /dev/null

                kill $poise_pid; wait $poise_pid || true
                rm -f "$SWAYSOCK" "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"*
                LD_LIBRARY_PATH=/caller/lib poise --headless --socket "$WAYLAND_DISPLAY" \
                  --ipc-socket "$SWAYSOCK" > poise.log 2>&1 &
                poise_pid=$!
                for _ in $(seq 200); do [ -S "$SWAYSOCK" ] && break; sleep 0.05; done
                dump_child_env "$PWD/env-set"
                grep -qx 'LD_LIBRARY_PATH=/caller/lib' env-set || { cat env-set; exit 1; }
                if grep '^POISE_ORIG_' env-set; then exit 1; fi

                touch $out
              '';
        }
      );
    };
}
