{
  description = "Poise — a modern, visually refined Wayland tiling compositor built in Rust";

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
          libdrm
          pixman
          libx11
          libxcursor
          libxi
          libxrandr
        ];

      nativeBuildDepsFor =
        pkgs: with pkgs; [
          pkg-config
          clang
          mold
          rustPlatform.bindgenHook
        ];

      sourceFor =
        pkgs: craneLib:
        let
          xmlFilter = path: _type: builtins.match ".*\\.xml$" path != null;
          pngFilter = path: _type: builtins.match ".*\\.png$" path != null;
        in
        pkgs.lib.cleanSourceWith {
          src = ./.;
          filter =
            path: type:
            (xmlFilter path type) || (pngFilter path type) || (craneLib.filterCargoSources path type);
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
            version = "0.2.0";
            strictDeps = true;
            nativeBuildInputs = nativeBuildDepsFor pkgs;
            buildInputs = runtimeDepsFor pkgs;
          };
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;
          poisePkg = craneLib.buildPackage (
            commonArgs
            // {
              inherit cargoArtifacts;
              doCheck = false;
              cargoExtraArgs = "--bin poise --bin poisectl";
              nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ pkgs.makeWrapper ];
              postInstall = ''
                mkdir -p $out/share/wayland-sessions
                cat > $out/share/wayland-sessions/poise.desktop <<'EOF'
[Desktop Entry]
Name=Poise
Comment=Modern Wayland tiling compositor with Liquid Glass
Exec=poise --drm
Type=Application
DesktopNames=sway
EOF
              '';
              postFixup = ''
                wrapProgram $out/bin/poise \
                  --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath (runtimeDepsFor pkgs)}"
              '';
              passthru.providedSessions = [ "poise" ];
            }
          );
        in
        {
          default = poisePkg;
          poise = poisePkg;
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          runtimeDeps = runtimeDepsFor pkgs;
        in
        {
          default = pkgs.mkShell {
            nativeBuildInputs =
              (nativeBuildDepsFor pkgs)
              ++ (with pkgs; [
                cargo
                rustc
                rust-analyzer
                clippy
                rustfmt
                cargo-nextest
                just
                sccache
                wayland-protocols
              ]);

            buildInputs = runtimeDeps;

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeDeps;
            __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
          };
        }
      );

      checks = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          craneLib = crane.mkLib pkgs;
          src = sourceFor pkgs craneLib;
          commonArgs = {
            inherit src;
            pname = "poise";
            version = "0.2.0";
            strictDeps = true;
            nativeBuildInputs = nativeBuildDepsFor pkgs;
            buildInputs = runtimeDepsFor pkgs;
          };
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;
        in
        {
          build = self.packages.${system}.poise;

          fmt = craneLib.cargoFmt {
            inherit src;
            pname = "poise";
            version = "0.2.0";
          };

          clippy = craneLib.cargoClippy (
            commonArgs
            // {
              inherit cargoArtifacts;
              cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
            }
          );

          tests = craneLib.cargoNextest (
            commonArgs
            // {
              inherit cargoArtifacts;
              cargoNextestExtraArgs = "--workspace";
              LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (runtimeDepsFor pkgs);
              __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
              LIBGL_ALWAYS_SOFTWARE = "1";
              GALLIUM_DRIVER = "llvmpipe";
              MESA_SHADER_CACHE_DISABLE = "true";
            }
          );
        }
      );
    };
}
