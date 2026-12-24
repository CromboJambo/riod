# Hermetic builds per ADR-019 Phase 2 (crabjar specs/ADRs/ADR-019).
#
# Same design as the crabjar flake: toolchain from rust-toolchain.toml via
# fenix (single source of truth, shared hash with crabjar — identical channel
# manifest), inputs pinned by flake.lock. Nix builds have no .git so build.rs
# stamps report "unknown"; the flake.lock + store path is the reproducible
# identity. aarch64 cross-builds deferred (dep tree is pure Rust — see ADR).
{
  description = "riod — hermetic Rust builds (ADR-019 Phase 2)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, fenix, crane, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      perSystem = system:
        let
          pkgs = nixpkgs.legacyPackages.${system};

          # Channel-manifest hash — identical to crabjar's (same toolchain file).
          toolchain = fenix.packages.${system}.fromToolchainFile {
            file = ./rust-toolchain.toml;
            sha256 = "sha256-A1abGIbOtcBSdrUMhDGrER3pRM1hQP4fp9gh3Y4PKc8=";
          };

          craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

          # Source = the flake's git-tracked copy (`self`); same reasoning as
          # crabjar's flake. riod currently has no include_str! data-file deps
          # (verified 2026-12-24), so cleanCargoSource would also work — `self`
          # is kept for uniformity and because it excludes ignored junk by
          # construction. No .git inside → build.rs stamps report "unknown".
          src = self;

          commonArgs = {
            inherit src;
            strictDeps = true;
          };

          cargoArtifacts = craneLib.buildDepsOnly (commonArgs // {
            pname = "riod-deps";
            version = "0.1.1";
            cargoBuildExtraArgs = "-p riod";
          });
        in
        {
          # Build note (2026-12-24): crabjar-guard is a vendored snapshot path dep
          # (vendor/crabjar-guard) — crane cannot vendor cross-repo git deps
          # hermetically. Provenance + sync rules: vendor/crabjar-guard/VENDORED.md;
          # diagnosis: ADR-019 Phase 2 log (crabjar repo).
          packages.default = craneLib.buildPackage (commonArgs // {
            pname = "riod";
            version = "0.1.1";
            inherit cargoArtifacts;
            cargoBuildExtraArgs = "-p riod";
            # Artifact production only — tests run in the cargo/CI flow.
            doCheck = false;
          });
          devShells.default = craneLib.devShell {
            packages = [ toolchain pkgs.git ];
            # fenix's prebuilt rustc links libz.so.1 by bare SONAME; the build
            # sandbox resolves it via stdenv, but a dev shell needs it explicit.
            shellHook = # sh
              ''
                export LD_LIBRARY_PATH="${pkgs.zlib.out}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
              '';
          };
        };
      all = nixpkgs.lib.genAttrs systems perSystem;
    in
    {
      packages = nixpkgs.lib.mapAttrs (_s: out: out.packages) all;
      devShells = nixpkgs.lib.mapAttrs (_s: out: out.devShells) all;
    };
}