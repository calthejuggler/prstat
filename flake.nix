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
            license = pkgs.lib.licenses.mit;
            homepage = "https://github.com/calthejuggler/prstat";
          };
        };
        default = prstat;
      });

      homeManagerModules.default = import ./nix/hm-module.nix self;

      checks = forAllSystems (
        pkgs:
        let
          inherit (pkgs) lib;
          # The Home Manager module, evaluated with just the two options it sets.
          hm = lib.evalModules {
            specialArgs = { inherit pkgs; };
            modules = [
              (import ./nix/hm-module.nix self)
              {
                options.home.packages = lib.mkOption { type = lib.types.listOf lib.types.package; };
                options.xdg.configFile = lib.mkOption { type = lib.types.attrsOf lib.types.attrs; };
                config.programs.prstat = {
                  enable = true;
                  settings = {
                    repos = [ "a/b" ];
                    bot.login = "x";
                    reviewers.ignore = [ "y" ];
                  };
                };
              }
            ];
          };
          rendered = hm.config.xdg.configFile."prstat/config.toml".source;
        in
        {
          # Builds the package, which runs the test suite.
          package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
          # The module installs the package and writes settings as the TOML
          # keys the binary parses.
          hm-module =
            assert lib.length hm.config.home.packages == 1;
            pkgs.runCommand "prstat-hm-module-check" { } ''
              grep -F 'repos = ["a/b"]' ${rendered}
              grep -F 'login = "x"' ${rendered}
              grep -F 'ignore = ["y"]' ${rendered}
              touch $out
            '';
        }
      );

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
            lefthook
            nixfmt
          ];
          shellHook = ''
            lefthook install >/dev/null
          '';
        };
      });
    };
}
