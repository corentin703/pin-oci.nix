{
  description = "One rootless Podman project, its user and its network";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    # No `inputs.nixpkgs.follows`, on purpose: it would defeat the binary cache (see the README).
    pin-oci.url = "github:corentin703/pin-oci.nix/stable";
  };

  outputs =
    { nixpkgs, pin-oci, ... }:
    let
      # Replace with your own hardware-configuration.nix. Only here so the example evaluates.
      host = {
        system.stateVersion = "26.05";
        boot.loader.grub.devices = [ "nodev" ];
        fileSystems."/" = {
          device = "none";
          fsType = "tmpfs";
        };
      };
    in
    {
      nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          pin-oci.nixosModules.default
          ./users.nix
          ./containers.nix
          host
        ];
      };
    };
}
