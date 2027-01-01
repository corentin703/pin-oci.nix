{
  eval,
  with',
  web,
  lockOk,
  ...
}:

# `virtualisation.pin-oci.binaryCache.enable`: the host opts in to the cache of the CLI.
let
  url = "https://pin-oci.cachix.org";
  key = "pin-oci.cachix.org-1:rnJNoJhMLyEkTckqap7U3sTpic1xvACQlpSNqFHTPys=";
  enabled.virtualisation.pin-oci.binaryCache.enable = true;

  added = config: {
    substituters = config.nix.settings.extra-substituters or [ ];
    keys = config.nix.settings.extra-trusted-public-keys or [ ];
  };
  nothing = {
    substituters = [ ];
    keys = [ ];
  };
  both = {
    substituters = [ url ];
    keys = [ key ];
  };
in
{
  tests = {
    testBinaryCacheOffByDefault = {
      expr = added (eval [ (with' lockOk web) ]);
      expected = nothing;
    };
    testBinaryCacheExplicitlyOff = {
      expr = added (eval [ { virtualisation.pin-oci.binaryCache.enable = false; } ]);
      expected = nothing;
    };
    testBinaryCacheEnabled = {
      expr = added (eval [
        (with' lockOk web)
        enabled
      ]);
      expected = both;
    };
    testBinaryCacheWithoutContainers = {
      expr = added (eval [ enabled ]);
      expected = both;
    };
    testBinaryCacheKeepsHostCaches = {
      # Both stay; the merge order is not part of the contract.
      expr =
        builtins.sort builtins.lessThan
          (added (eval [
            enabled
            { nix.settings.extra-substituters = [ "https://example.org" ]; }
          ])).substituters;
      expected = [
        "https://example.org"
        url
      ];
    };
    testBinaryCacheKeepsDefaults = {
      expr =
        let
          config = eval [ enabled ];
          plain = eval [ ];
        in
        config.nix.settings.substituters == plain.nix.settings.substituters
        && config.nix.settings.trusted-public-keys == plain.nix.settings.trusted-public-keys;
      expected = true;
    };
  };
}
