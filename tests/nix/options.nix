{
  lib,
  system,
  eval,
  with',
  failed,
  fails,
  lockOk,
  ...
}:

# Every oci-containers option must keep working through pin-oci: a container defined with
# pin-oci must produce exactly what the same container defined directly would.
let
  pinned = "docker.io/library/caddy@sha256:${
    lib.concatStrings (lib.replicate 64 (if system == "aarch64-linux" then "c" else "a"))
  }";

  # Every option of the container submodule that makes sense without login/image files.
  rich = {
    cmd = [
      "--flag"
      "x y"
    ];
    entrypoint = "/bin/entry";
    environment = {
      A = "1";
      B = "two words";
    };
    environmentFiles = [ ./fixtures/ok.lock ];
    ports = [
      "80:80"
      "127.0.0.1:8443:443/tcp"
    ];
    user = "1000:1000";
    volumes = [ "/srv:/srv:ro" ];
    labels.l = "v";
    workdir = "/w";
    hostname = "h";
    log-driver = "journald";
    pull = "always";
    autoStart = false;
    privileged = true;
    autoRemoveOnStop = false;
    capabilities = {
      NET_ADMIN = true;
      SYS_ADMIN = false;
    };
    devices = [ "/dev/fuse" ];
    tmpFs."/run" = [
      "noexec"
      "size=64m"
    ];
    networks = [ "host" ];
    extraOptions = [
      "--init"
      "--memory=64m"
    ];
    preRunExtraOptions = [ "--log-level=debug" ];
    serviceName = "custom-web";
    podman = {
      user = "root";
      sdnotify = "container";
    };
  };

  viaPinOci = eval [
    (with' lockOk {
      web = rich // {
        image = "caddy:2-alpine";
      };
    })
  ];
  direct = eval [
    {
      virtualisation.oci-containers.containers.web = rich // {
        image = pinned;
      };
    }
  ];

  container = c: lib.filterAttrs (n: _: n != "image") c.virtualisation.oci-containers.containers.web;
  unit = c: c.systemd.services.custom-web;

  # ---- dependsOnUnits ----
  deps =
    containers:
    eval [
      (with' lockOk containers)
    ];
  img = "caddy:2-alpine";
  count = x: xs: lib.count (y: y == x) xs;
in
{
  tests = {
    testEveryContainerOptionBehavesLikeOciContainers = {
      expr = container viaPinOci == container direct;
      expected = true;
    };
    testTheGeneratedUnitIsIdenticalToTheDirectOne = {
      expr = {
        script = (unit viaPinOci).script == (unit direct).script;
        pinnedImage = lib.hasInfix pinned (unit viaPinOci).script;
        serviceConfig = (unit viaPinOci).serviceConfig == (unit direct).serviceConfig;
        wantedBy = (unit viaPinOci).wantedBy == (unit direct).wantedBy;
        after = (unit viaPinOci).after == (unit direct).after;
        requires = (unit viaPinOci).requires == (unit direct).requires;
      };
      expected = {
        script = true;
        pinnedImage = true;
        serviceConfig = true;
        wantedBy = true;
        after = true;
        requires = true;
      };
    };
    testNoOptionIsLostOrAdded = {
      expr =
        let
          pinOci = builtins.attrNames (
            # `pullImage`, `lockFile` and `dependsOnUnits` are the options pin-oci adds; they
            # are consumed, never forwarded.
            removeAttrs viaPinOci.virtualisation.pin-oci.containers.web [
              "_module"
              "pullImage"
              "lockFile"
              "dependsOnUnits"
            ]
          );
          oci = builtins.attrNames direct.virtualisation.oci-containers.containers.web;
        in
        pinOci == oci;
      expected = true;
    };
    testDocumentedOptionsAreAllCovered = {
      # `rich` must set every option of the submodule that has no mandatory side input,
      # otherwise a new nixpkgs option would silently escape this comparison.
      expr = lib.subtractLists (
        builtins.attrNames rich
        ++ [
          "image"
          "imageFile"
          "imageStream"
          "login"
          "dependsOn"
        ]
      ) (builtins.attrNames direct.virtualisation.oci-containers.containers.web);
      expected = [ ];
    };

    # ---- dependsOnUnits ----
    testDependsOnUnitsOrdersTheContainerUnit = {
      expr =
        let
          u =
            (deps {
              web = {
                image = img;
                dependsOnUnits = [
                  "mysql.service"
                  "postgresql.service"
                ];
              };
            }).systemd.services.podman-web;
        in
        {
          after = lib.subtractLists [ "network-online.target" ] u.after;
          requires = u.requires;
        };
      expected = {
        after = [
          "mysql.service"
          "postgresql.service"
        ];
        requires = [
          "mysql.service"
          "postgresql.service"
        ];
      };
    };
    testDependsOnUnitsFollowsAnExplicitServiceName = {
      expr =
        (deps {
          web = {
            image = img;
            serviceName = "custom-web";
            dependsOnUnits = [ "mysql.service" ];
          };
        }).systemd.services.custom-web.requires;
      expected = [ "mysql.service" ];
    };
    testDependsOnUnitsIsNeverForwardedToOciContainers = {
      expr =
        (deps {
          web = {
            image = img;
            dependsOnUnits = [ "mysql.service" ];
          };
        }).virtualisation.oci-containers.containers.web
          ? dependsOnUnits;
      expected = false;
    };
    testNoDependsOnUnitsAddsNoUnit = {
      expr = (deps { web.image = img; }).systemd.services.podman-web.requires;
      expected = [ ];
    };
    testDependsOnUnitsDoesNotTouchOtherContainers = {
      expr =
        (deps {
          web = {
            image = img;
            dependsOnUnits = [ "mysql.service" ];
          };
          other.image = img;
        }).systemd.services.podman-other.requires;
      expected = [ ];
    };
    testDependsOnUnitsDropsWhatDependsOnImplies = {
      expr =
        let
          u =
            (deps {
              db.image = img;
              web = {
                image = img;
                dependsOn = [ "db" ];
                dependsOnUnits = [
                  "podman-db.service"
                  "mysql.service"
                ];
              };
            }).systemd.services.podman-web;
        in
        {
          db = count "podman-db.service" u.requires;
          dbAfter = count "podman-db.service" u.after;
          mysql = count "mysql.service" u.requires;
        };
      expected = {
        db = 1;
        dbAfter = 1;
        mysql = 1;
      };
    };
    testDependsOnUnitsDedupAnswersToTheDependencyServiceName = {
      expr =
        let
          u =
            (deps {
              db = {
                image = img;
                serviceName = "custom-db";
              };
              web = {
                image = img;
                dependsOn = [ "db" ];
                dependsOnUnits = [ "custom-db.service" ];
              };
            }).systemd.services.podman-web;
        in
        count "custom-db.service" u.requires;
      expected = 1;
    };
    testDependsOnUnitsKeepsAnUnrelatedUnitNamedLikeAContainer = {
      expr =
        let
          u =
            (deps {
              db.image = img;
              cache.image = img;
              web = {
                image = img;
                dependsOn = [ "db" ];
                dependsOnUnits = [ "podman-cache.service" ];
              };
            }).systemd.services.podman-web;
        in
        lib.elem "podman-cache.service" u.requires;
      expected = true;
    };
    testDependsOnUnitsRepeatedInOneListIsOneEntry = {
      expr =
        count "mysql.service"
          (deps {
            web = {
              image = img;
              dependsOnUnits = [
                "mysql.service"
                "mysql.service"
              ];
            };
          }).systemd.services.podman-web.requires;
      expected = 1;
    };
    testDependsOnUnitsWithoutSuffixIsRejected = {
      expr =
        fails
          (deps {
            web = {
              image = img;
              dependsOnUnits = [ "mysql" ];
            };
          }).systemd.services.podman-web.requires;
      expected = true;
    };
    testDependsOnUnitsAddsNoUnitWhileTheLockfileIsMissing = {
      expr =
        let
          c = eval [
            (with' ./fixtures/absent.lock {
              web = {
                image = img;
                dependsOnUnits = [ "mysql.service" ];
              };
            })
          ];
        in
        c.systemd.services ? podman-web;
      expected = false;
    };
  };
}
