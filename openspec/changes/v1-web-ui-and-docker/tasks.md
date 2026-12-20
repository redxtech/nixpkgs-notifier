# Tasks

## 1. On-Demand Poll API and CLI Support

- [x] 1.1 Derive `Serialize`/`Deserialize` on `PollCycleReport`, serialize concurrent `Poller::poll_cycle` calls with an async mutex, add `trigger_poll` to `ItemService`, expose `POST /api/v1/poll` in `src/api.rs` and `nixpkgs-notifier poll` in `src/cli.rs`, and verify unit tests pass with `nix develop --command cargo test`.

## 2. Embedded Web Dashboard UI

- [x] 2.1 Create `web/index.html`, `web/styles.css`, and `web/app.js` implementing item ingestion, status filter tabs (`active`, `completed`, `all`), search filtering, milestone progress pipelines, item removal, manual poll trigger, and the milestone event log.
- [x] 2.2 Create `src/web.rs` serving embedded `GET /` and `/assets/{styles.css,app.js,icon.svg}` routes, mount them in `src/api.rs`, and verify HTTP asset and dashboard integration tests pass with `nix develop --command cargo test`.

## 3. Nix Flake Docker Image and Documentation

- [x] 3.1 Update `flake.nix` `cleanSourceWith` to include `web/` and `assets/`, add `packages.<system>.dockerImage` (`pkgs.dockerTools.buildLayeredImage`) and a Linux flake check, document the web dashboard, `poll` command, and Docker usage in `README.md`, and verify `nix build .#dockerImage` and `nix flake check` succeed.
