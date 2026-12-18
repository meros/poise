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
        in
        pkgs.lib.cleanSourceWith {
          src = ./.;
          filter = path: type: (xmlFilter path type) || (craneLib.filterCargoSources path type);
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
            version = "0.1.0";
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
              postFixup = ''
                wrapProgram $out/bin/poise \
                  --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath (runtimeDepsFor pkgs)}"
              '';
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
            version = "0.1.0";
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
            version = "0.1.0";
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
            }
          );
        }
      );
    };
}
