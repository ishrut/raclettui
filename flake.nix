{
  description = "raclettui: Ratatui backend for Wayland layer shell surfaces";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      # Wayland only
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      cargoToml = lib.importTOML ./Cargo.toml;

      # native libraries the crate links against
      nativeDeps = pkgs: {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [
          pkgs.wayland
          pkgs.libxkbcommon
        ];
      };
    in
    {
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell (
          nativeDeps pkgs
          // {
            packages = with pkgs; [
              cargo
              rustc
              clippy
              rustfmt
              rust-analyzer
              wgsl-analyzer
              # vulkaninfo, to debug adapter selection
              vulkan-tools
            ];

            RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
            # wgpu loads libvulkan with dlopen, so it is not in the RUNPATH of
            # binaries built in this shell
            LD_LIBRARY_PATH = lib.makeLibraryPath [ pkgs.vulkan-loader ];
          }
        );
      });

      # `nix flake check`: clippy and the unit / doc tests. Tests needing a
      # GPU or a compositor are `#[ignore]`d and don't run in the sandbox.
      checks = forAllSystems (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage (
          nativeDeps pkgs
          // {
            pname = cargoToml.package.name;
            inherit (cargoToml.package) version;
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./README.md
                ./src
                ./examples
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = (nativeDeps pkgs).nativeBuildInputs ++ [ pkgs.clippy ];

            buildPhase = ''
              runHook preBuild
              cargo clippy --offline --all-targets --all-features -- --deny warnings
              runHook postBuild
            '';
            checkPhase = ''
              runHook preCheck
              cargo test --offline --all-features
              runHook postCheck
            '';
            # a library, nothing to install
            installPhase = "touch $out";
          }
        );
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
