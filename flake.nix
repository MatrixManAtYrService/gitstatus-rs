{
  description = "gitstatusd rewritten in Rust on top of gitoxide";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "aarch64-linux" "x86_64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      package = { lib, rustPlatform, gitstatusVersion ? "v1.5.5" }:
        rustPlatform.buildRustPackage {
          pname = "gitstatusd-rs";
          version = "1.5.5";
          # Only what the build reads, so that editing docs doesn't rebuild the daemon.
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ./tests ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          # Reported by --version and matched against the bindings' --version-glob.
          env.GITSTATUS_VERSION = gitstatusVersion;
          # The tests need git and the original gitstatusd; see `checks` below.
          doCheck = false;
          meta = {
            description = "gitstatusd rewritten in Rust on top of gitoxide, with SHA-256 support";
            license = lib.licenses.gpl3Plus;
            mainProgram = "gitstatusd";
            platforms = lib.platforms.unix;
          };
        };
    in
    {
      # `nix build` gives result/bin/gitstatusd; `nix run . -- --help` runs it.
      #
      # The shell bindings refuse a daemon whose version differs from the one they were
      # released with. To pair the daemon with bindings other than v1.5.5:
      #
      #   packages.default.override { gitstatusVersion = "v1.5.4"; }
      packages = forAllSystems (pkgs: {
        default = pkgs.callPackage package { };
      });

      # For use from another flake: `pkgs.gitstatusd-rs` after adding this overlay.
      overlays.default = final: prev: {
        gitstatusd-rs = final.callPackage package { };
      };

      # `nix flake check` runs the test suite, which builds repositories with git and
      # compares the daemon against the original gitstatusd from nixpkgs.
      checks = forAllSystems (pkgs: {
        default = (pkgs.callPackage package { }).overrideAttrs (old: {
          pname = "gitstatusd-rs-tests";
          doCheck = true;
          # Debug builds verify the staged scan against gitoxide on every request and use a
          # short distrust window for the untracked cache, which the scenarios are timed for.
          checkType = "debug";
          nativeCheckInputs = (old.nativeCheckInputs or [ ]) ++ [ pkgs.git pkgs.gitstatus ];
        });
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            # Toolchain
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer

            # Native build dependencies that gix's C-backed features may want
            pkg-config
            cmake

            # Running and comparing against the original
            git
            zsh
            gitstatus # upstream gitstatusd + the zsh/bash bindings
            hyperfine
          ] ++ lib.optionals stdenv.isDarwin [ libiconv ];

          # Lets rust-analyzer find the standard library sources.
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });
    };
}
