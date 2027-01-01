{ config, lib, ... }:

# Opt-in binary cache of the CLI. A flake input's `nixConfig` is ignored, so the host asks for it.
# The values are read from `nixConfig`, which Nix requires to be literal: one source for both.
let
  inherit ((import ../flake.nix).nixConfig) extra-substituters extra-trusted-public-keys;
in
{
  options.virtualisation.pin-oci.binaryCache.enable = lib.mkOption {
    type = lib.types.bool;
    default = false;
    description = ''
      Add the public binary cache of the `pin-oci` CLI and its key to `nix.settings`, as
      `extra-*` settings. This trusts a third-party key. It applies once the configuration has
      been switched to, and does not depend on `virtualisation.pin-oci.enable`.
    '';
  };

  config = lib.mkIf config.virtualisation.pin-oci.binaryCache.enable {
    nix.settings = { inherit extra-substituters extra-trusted-public-keys; };
  };
}
