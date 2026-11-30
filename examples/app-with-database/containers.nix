# Miniflux and its PostgreSQL database, declared as one project: containers
# `miniflux-app` and `miniflux-db`, volume `miniflux_db_data`, and the target
# `podman-miniflux.target` to restart both at once.
{
  virtualisation.oci-containers.backend = "podman"; # or "docker"

  virtualisation.pin-oci = {
    enable = true;
    lockFile = ./pin-oci.lock;

    projects.miniflux = {
      enable = true;
      networks.default.enable = true; # services reach each other by name: `db`

      # Both services read /run/secrets: wait for the unit that writes it (sops-nix here; use
      # the unit of your own secrets tool). Full unit names, suffix included. The unit is not
      # checked at evaluation: if it does not exist, the containers fail to start.
      # `dependsOn = [ "db" ]` below is the same thing between two services of the project.
      dependsOnUnits = [ "sops-install-secrets.service" ];

      services = {
        db = {
          image = "postgres:17-alpine";
          environment = {
            POSTGRES_USER = "miniflux";
            POSTGRES_DB = "miniflux";
          };
          # POSTGRES_PASSWORD=... Keep secrets out of the Nix store.
          environmentFiles = [ "/run/secrets/miniflux-db.env" ];
          volumes = [ "db_data:/var/lib/postgresql/data" ];
        };

        app = {
          image = "miniflux/miniflux:latest";
          dependsOn = [ "db" ];
          ports = [ "8080:8080" ];
          environment.RUN_MIGRATIONS = "1";
          # DATABASE_URL=postgres://miniflux:<password>@db/miniflux?sslmode=disable
          environmentFiles = [ "/run/secrets/miniflux-app.env" ];
        };
      };

      volumes.db_data = { };
    };
  };
}
