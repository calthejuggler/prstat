# Home Manager module for prstat. The TOML schema is the only schema:
# `settings` is written as-is to ~/.config/prstat/config.toml.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.prstat;
  toml = pkgs.formats.toml { };
in
{
  options.programs.prstat = {
    enable = lib.mkEnableOption "prstat, a board of your open pull requests";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "prstat.packages.\${system}.default";
      description = "The prstat package to install.";
    };

    settings = lib.mkOption {
      type = toml.type;
      default = { };
      example = lib.literalExpression ''
        {
          repos = [ "my-org/my-repo" "my-org/*" ];
          bot = {
            login = "my-review-bot";
            name = "bot";
            status_marker = "<!-- my-review-bot:review-status -->";
            status_submitted = "Review submitted";
            question_marker = "<!-- my-review-bot:question";
          };
          reviewers.ignore = [ "coderabbitai" ];
        }
      '';
      description = ''
        Contents of {file}`$XDG_CONFIG_HOME/prstat/config.toml`. See the README
        for every key. Left empty, no config file is written.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
    xdg.configFile."prstat/config.toml" = lib.mkIf (cfg.settings != { }) {
      source = toml.generate "prstat-config.toml" cfg.settings;
    };
  };
}
