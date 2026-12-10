{
  description = "prstat: a board of your open pull requests, sorted by what each needs next";

  inputs.nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
    in
    {
      packages = forAllSystems (pkgs: rec {
        prstat = pkgs.rustPlatform.buildRustPackage {
          pname = "prstat";
          inherit (cargoToml.package) version;
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          # nixpkgs builds aws-lc-sys against its shared aws-lc rather than the bundled copy.
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.aws-lc ];
          meta = {
            description = cargoToml.package.description or "A board of your open pull requests";
            mainProgram = "prstat";
          };
        };
        default = prstat;
      });

      homeManagerModules.default = import ./nix/hm-module.nix self;

      checks = forAllSystems (pkgs: {
        # Nix-shaped settings must render to the TOML keys the binary parses.
        hm-config =
          let
            rendered = (pkgs.formats.toml { }).generate "config.toml" {
              repos = [ "a/b" ];
              bot.login = "x";
              reviewers.ignore = [ "y" ];
            };
          in
          pkgs.runCommand "prstat-hm-config-check" { } ''
            grep -F 'repos = ["a/b"]' ${rendered}
            grep -F 'login = "x"' ${rendered}
            grep -F 'ignore = ["y"]' ${rendered}
            touch $out
          '';
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer
            bacon
            gcc
            pkg-config
          ];
        };
      });
    };
}
