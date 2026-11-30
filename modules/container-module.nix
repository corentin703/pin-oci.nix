# Same options as oci-containers, derived from the host configuration, plus `pullImage`.
{ options, utils }:
{ lib, ... }:
{
  imports = options.virtualisation.oci-containers.containers.type.nestedTypes.elemType.getSubModules;

  options.pullImage = lib.mkOption {
    type = lib.types.nullOr lib.types.bool;
    default = null;
    example = true;
    description = ''
      Fetch the image into the Nix store at build time (`dockerTools.pullImage`) instead of
      letting the runtime pull it. `null` follows `virtualisation.pin-oci.pullImage`.
      Needs the `nixHash` that `pin-oci lock` records for such images.
    '';
  };

  options.dependsOnUnits = lib.mkOption {
    type = lib.types.listOf utils.systemdUtils.lib.unitNameType;
    default = [ ];
    example = [
      "mysql.service"
      "postgresql.service"
    ];
    description = ''
      systemd units the container's unit needs: each one is added to its `After` and `Requires`.
      Full unit names, suffix included, as in `systemd.services.<name>.after`. A unit that does not
      exist makes the container fail to start. Units already implied by `dependsOn` are not
      repeated.
    '';
  };

  # Set by `projects.<name>.lockFile`; never by hand. `null`: the host's lockFile.
  options.lockFile = lib.mkOption {
    type = lib.types.nullOr lib.types.path;
    default = null;
    internal = true;
    visible = false;
    description = "Lockfile this container's image is locked in.";
  };
}
