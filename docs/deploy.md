# Deploying Wardenlens with Docker (#69)

Files: `docker/Dockerfile`, `compose.yaml`, `docker/entrypoint.sh`, `docker/env.example`, `docs/config.docker.toml`.
Decisions are in ADR 0003 (base image), 0004 (API, healthcheck), 0005 (volumes, seccomp, archive), 0006 (key file) and 0017 (video decoder).

## What the image is

A multi-stage build. The builder is `rust:1.100.0-slim-bookworm` (the version in `rust-toolchain.toml`) and runs
`cargo build --release --locked -p wardenlens-cli`; the C compiler for `rusqlite` `bundled` comes with that image. The runtime is
`nvidia/cuda:12.9.1-base-ubuntu24.04` with CA certificates, the `wardenlens` binary, the video decoder and the web UI, with
`NVIDIA_DRIVER_CAPABILITIES=compute,video,utility`. Both base images are **pinned by digest**; to update a pin, resolve the new
tag with `docker buildx imagetools inspect <image:tag>`, review it and edit `docker/Dockerfile` and `scripts/tests/fixtures/dockerfile-stages.txt`
(`scripts/tests/docker.test.sh` fails on an unpinned `FROM`, and when the two files differ). The service runs as the fixed non-root **uid/gid 10001**. There is no
`curl`: the healthcheck is `wardenlens health`.

The image also carries the web UI (#289, ADR 0010 section 6). A separate `ui-build` stage (the same pinned Rust image,
`WORKDIR /wardenlens-ui-build`) installs the `wasm32-unknown-unknown` target and the pinned `wasm-bindgen-cli`, runs
`cargo fetch --locked` and `scripts/ui-build`, and the runtime stage copies `target/ui/dist` to
`/usr/local/share/wardenlens/ui` as its own read-only layer; `docs/config.docker.toml` points `ui.assets_dir` there. The
`.dockerignore` admits `docs/openapi.json` and `scripts/ui-build` for that stage and nothing else from `docs/` and `scripts/`.
`scripts/ui-build` finds its root from its own location and needs no git, so the stage has no `.git` and no git binary; it requires the root
`Cargo.toml`, `crates/wardenlens-ui/Cargo.toml` and `docs/openapi.json`, all of which the stage copies.
The server stage still builds only `-p wardenlens-cli`, so the image's server build never compiles Leptos.
At start-up `serve` loads the bundle once (a UI change needs a restart). A missing or invalid bundle (a symlink, a `..` name,
a size or digest mismatch, a cap exceeded) logs **one** `ERROR` line with a fixed reason code and no path, and the service runs
without a UI: every path outside `/api/` answers `404`, and recording and the API are unaffected. Check the log for
`UI bundle loaded` after a deploy. The `ui-build` stage needs the network and `scripts/ui-build` (task #283); it has not been
built in this repository's gate.

No secret is in the image or in an environment variable. `.dockerignore` excludes `/secrets/`, `*.key`, `*.secret*`, `*.local.*` and
`.env*` at any depth (Docker matches its patterns from the context root, so the nested `**/` forms are listed too), and `.gitignore`
excludes `/secrets/`, `*.key`, `*.secret*`, `*.local.*` and `.env*`.

## The video decoder

The video analysis (ADR 0017) decodes the sub stream of each analysed camera with **ffmpeg 8.1.4**, built in the image build from the pinned source of
ffmpeg.org: one static program with the H.264 decoder, the MP4 reader and scaling only, at `/usr/local/libexec/wardenlens/ffmpeg`, owned by root. It is
LGPL-2.1-or-later; the licence text, the source address, its sha256 and the build options are in `/usr/local/share/licenses/ffmpeg/`. The program also
contains the static C library (glibc) of the pinned builder image; the file `SOURCE` there names its version. `make`, `nasm` and
`xz-utils` are in the build stage only.

| | |
|---|---|
| image size | the decoder file is 4.6 MiB; the whole image is 591 MB, against 584 MB before. The first build also downloads 11.2 MiB of source and compiles for about 3 minutes of CPU time |
| CPU | five sub streams: about 11 % of one core for decoding, about 17 % with the analysis. All decoders share one core at low priority |
| memory | at most 35 MiB per camera, 156 MiB for five; the hard limit is 512 MiB per decoder |
| GPU | not used |
| kernel | **Linux 6.12 or later with Landlock** (`uname -r`; `landlock` in `/sys/kernel/security/lsm`). The Ubuntu 24.04 release kernel, 6.8, is too old |

The CPU and memory figures are those of ADR 0017 (sections 2, 3 and 10; synthetic video, so real video can cost more).

Each decoder locks itself into a sandbox before it sees video. It has no weaker mode: where the sandbox cannot be set up, nothing is decoded.

**When the decoder or the sandbox is missing**, recording, live view and events go on. Only the filtering of false alarms stops: **every event is
shown**. From #822 on, which connects the analysis to `serve`, the analysis state of the camera, and one log line per change with the camera id, name the
cause (ADR 0017 section 9):

| cause | meaning | what to do |
|---|---|---|
| `decoder_missing` | the file is not in the image | use an image that `docker/Dockerfile` built |
| `sandbox_unavailable` | a kernel before 6.12 or without Landlock, the service runs as root, or a limit could not be set | see the check below for the reason |
| `decoder_failed` | the decoder ended or gave no pictures; it is started again after 1 to 60 s | look at the log; it has the decoder's last messages |

**What the filter decides** is in the log too (#824): one line `motion event judged` per judgement, with the camera id, the event, the verdict and the
reason. `usual_motion` hides the event from Recent, unless the verdict came too late; every other reason shows it. The line is written before the event
service takes the verdict, so **Recent is right where the two differ**; a verdict that was not taken has the line `the engine refused a verdict` at `debug`.

The value `mask` in these lines says how what was learned is used:

| `mask` | meaning |
|---|---|
| `off` | a user has switched the filter of this camera off, so nothing is hidden. The learning goes on |
| `learning` | nothing is learned yet, or all of it was removed or locked by a user, so nothing is hidden. That takes days of running analysis; a restart or an update does not start it again |
| `active` | usual motion in the learned places is hidden |
| `too_large` | the learned places cover more than a quarter of the picture, so nothing is hidden |
| `loading` | what is stored is not read yet, or has to be read again, so nothing is hidden |
| `not_used` | nothing is hidden for this camera until the next start; an earlier warning names the reason |

A line `a place with usual motion was learned` comes when a place is added; its `mask` says whether motion there is hidden from now on. The warning `the judge of
the motion events has ended` means that nothing of that camera is filtered until the next start; its events are all shown. A clean stop logs the number of
events by verdict for each camera.

**What was learned survives a restart and an update** (#827). It is in the index (`index.db`), so a backup of that file has it too. **Restore
`index.db` and `vault.db` from the same backup**: the addresses are in `vault.db`, and what was learned belongs to the address of its time. Otherwise run
`camera learn-again` (below) for every camera whose address changed since the backup. Right after a start there is one line per analysed camera, `usual motion known at the start`:

| field | meaning |
|---|---|
| `is_stored` | `true`: the camera goes on with what it learned before. `false`: nothing was stored, or it could not be used |
| `day_cells`, `infrared_cells` | how much of the picture is known as a place with usual motion, by day and in infrared, of 768 cells (32 across, 24 down). 0 is normal in the first days |
| `mask_by_day`, `mask_in_infrared` | how it is used, as in the table above |

Filtering begins about 8 s after the first video of the sub stream. The time while the service is off does not count for the learning, and the clock of the
host does not matter. What was learned is saved at the end of 5 minutes with something new, otherwise once an hour of analysed video, and at a clean stop. **A crash loses
the learning since the last save**: up to 5 minutes of something new, and up to about an hour of counted quiet time. No learned place is lost.

| warning | what to do |
|---|---|
| `the stored motion mask cannot be used; the camera learns again` | nothing; it comes once. The next save replaces the damaged value |
| `the stored motion mask could not be read` | nothing if `the stored motion mask was read at last` follows. All events are shown until then |
| `what is learned was not saved` | look for a full disk or another program that uses the index. It is tried every 5 minutes, and the line comes at most once an hour |
| `what is learned of this camera is no longer saved`, `the camera was removed or shows another view` | an import, `camera learn-again` or `camera remove` changed the camera while the service ran: restart the service |
| `reading what is known of this camera has failed` | a bug in the service, please report it. Nothing is filtered or saved for the camera until the next start: restart the service |
| `the areas drawn by hand cannot be read` | they are damaged or of a later version. Some may be locked, so nothing is hidden for the camera. Use the version that wrote them, or `camera learn-again` (below) |
| `no answer of the store says that a change of the motion mask is stored` | the line names who wanted it, what the areas and the `filter` would be after it (as below), and why it failed. If the reason leaves it open, the areas are read again at once, and `the motion mask was changed` follows if the change is stored. If the service stops before that, this line is the only one; after the start `GET /api/v1/cameras/{id}/motion-mask` shows what is stored |
| `the store has not answered a change of the motion mask for 5 s` | look for a full or very slow disk. Nothing is hidden for the camera until there is an answer. Then `the motion mask was changed` follows, or the warning above; the warning also if the service stops before there is one |
| `what was learned since the last save is lost` | nothing; `reason` says why: the stop had no time left for it, or it was not known which areas are stored. The learning goes on from the last save |

**Who changed the mask** is in the log: one line `the motion mask was changed` for each change that is stored, with the camera, `by` (the user or the API key), the
number of cells that are `added`, `removed`, `locked` and `not_watched` after it, and whether the `filter` is on. A large added area, and above all one that is `not_watched`, can hide much, so look here if a camera shows too little.

**After a camera was turned** or moved to another place, what it learned belongs to the old view and could hide events in the new one for up to 30 days
of analysed video. A restart does not clear it. Delete it, then restart the service, because the running one filters with it until then:

```sh
docker compose exec wardenlens wardenlens camera learn-again <camera id>
docker compose restart wardenlens
```

Areas drawn by hand are deleted with it, and its filter is on again if it was off. The camera, its login, its recordings and its events stay, and it learns its usual motion again. The other
cameras keep theirs.

### Motion detection per camera

Wardenlens can look for motion in the video itself, for cameras that send no motion events of their own (ADR 0019). **This version only stores the settings for
that; the service does not detect motion itself yet** (#849). They belong to the camera and are in the index (`index.db`), not in the configuration file:

```sh
docker compose exec wardenlens wardenlens camera motion <camera id>                        # show
docker compose exec wardenlens wardenlens camera motion <camera id> --detect on            # change one
docker compose exec wardenlens wardenlens camera motion <camera id> --sensitivity high --method census
```

| option | values | default | meaning |
|---|---|---|---|
| `--detect` | `auto`, `on`, `off` | `auto` | `auto` is on if the camera's model has no entry in the catalogue, or its entry lists no motion events that the service gets. If they are listed but cannot be received (no port, no channel number, no password), it stays off, because that is a fault to repair. Only the channel that the service uses counts: if a vendor channel with motion has no port, and the service therefore uses ONVIF, which lists no motion, `auto` is on |
| `--method` | `difference`, `average`, `mixture`, `census`, `flow` | `average` | how movement is found |
| `--sensitivity` | `low`, `medium`, `high` | `medium` | how large something must be to count; `high` finds the smallest |
| `--device` | `auto`, `cpu`, `gpu` | `auto` | where it is computed; `auto` is the CPU for now |

* So far the methods `difference`, `average` and `census` exist, and only the CPU. Another choice is stored and shown with a remark, and `average` or the CPU is used until an update brings it.
* `difference` compares each picture only with the two before it. It forgets a changed light or a parked car at once, but **it misses slow movement**, and no sensitivity
  removes that. `average` does not have these weaknesses to that degree. At the 5 pictures per second that are analysed:
  * **Across the picture:** a person who stands out moderately is missed if crossing the whole picture would take more than about 90 s at best, and about a minute in a soft picture. One who hardly
    stands out is missed already from about 20 s on.
  * **Towards the camera:** the outline moves slowly even at a normal pace, so the person is noticed much later than with `average`, at sensitivity `low` only a few metres away. In a
    calculated scene (a camera 2.5 m up that sees 90 degrees; a person 45 levels from the wall walks up from 12 m at 1.4 m/s) that was at 3.3 m instead of 9.2 m at `low`, and at 7.0 m instead of 10.3 m at `medium` and `high`.
  * **Away from the camera:** somebody who walks away and is already some metres off may not be noticed at all. In the same scene, starting at 8 m, no event started at any sensitivity; with `average` one did.
  * **A camera that sends 2 pictures per second or fewer:** `difference` starts no event, however fast somebody moves.
* `census` compares the texture of the picture and not its brightness. So light that changes evenly, or on one side and fading out across the picture, is no movement for it. For the second kind,
  as from a cloud, `average` starts an event. Whoever stops stays marked for about 1 s to some seconds: less than with `average` if they stand out clearly, but it can be more if they do not. What speaks against it:
  * **Noise in a dark picture counts as movement**, so expect false events at night. With strong noise the method never gets ready, and the camera is not watched. `average` stands about twice as much noise.
    This was calculated with raw noise; the compression in the camera takes some of it away.
  * **It misses somebody who hardly stands out from an even wall**, and no sensitivity removes that. With a sharp outline that is up to 8 levels (of 255) from a dark wall, 12 from a brighter
    one and 14 from a white one; `average` sees them from 11 levels on. A soft outline, as from a cheap lens, strong compression or something close to the camera, needs more: on the brighter wall
    a person is missed up to about 16 levels if the outline is 4 pixels wide, and up to about 28 if it is 8 pixels wide.
  * **Far away** such a person is seen later or not at all. In the calculated scene above, but 15 levels from the wall, that was at 2.8 m instead of 8.1 m at `low`, and at 7.8 m instead of 8.9 m
    at `medium` and `high`. At half the pace, in a soft picture or walking away from 6 m on, no event started; with `average` one did. These figures were measured once and have no test.
  * **Light with a visible edge** counts as movement, as a shadow, a window or a beam. So does light that takes the texture away: at half the brightness that does not happen yet, but brighter light does it as
    soon as something becomes white.
* For `auto` the command also looks whether the vault has a password for the camera. If the vault cannot be read, showing and changing still work, and the output says that the catalogue
  lists motion events and that the password was not checked. ONVIF is asked without a password too, so there a missing one is shown but is not taken for a fault.
* An unknown value is refused with the list of the valid ones (exit code 1), and nothing is changed.
* Each change is logged with `by="cli"`, the camera id, the setting, the old and the new value. The line is in the output of the command, **not in the log of the service**
  (`docker compose logs`), and `RUST_LOG=warn` hides it.
* An import and a new address keep the settings. `camera remove` deletes them: a camera that is added again under the same id starts with the defaults.

**Before the update** that brings these settings, stop the service and copy its state directory (`index.db` and `vault.db`, with any file beside them). The update
changes the index, and an older version then refuses it; see "Going back a version".

To see by hand why a decoder does not start:

```sh
docker compose exec -T wardenlens wardenlens decode-child /usr/local/libexec/wardenlens/ffmpeg </dev/null
```

A working decoder complains that it got no video (`moov atom not found`). Otherwise there is one line, `decode-child: program missing: ...`,
`decode-child: sandbox unavailable: ...` or `decode-child: not executed: ...`, with the reason.

**Task limit.** `pids_limit` in `compose.yaml` counts the threads of the service and of all decoders. 2048 allows for 16 analysed cameras at 70
each (the sum is in the file; ffmpeg itself needs about 10). For more cameras add 70 each in your copy, and in
`scripts/tests/fixtures/compose-service.txt` if you run the tests on it.

### Updating ffmpeg

Whoever maintains the image follows <https://ffmpeg.org/security.html>. An update is a normal change with a review:

1. Download the archive and its `.asc` from <https://ffmpeg.org/releases/>, check the signature against the FFmpeg release key
   `FCF9 86EA 15E6 E293 A564 4F10 B432 2F04 D676 58D8`, and take the sha256 of the file that you checked.
2. Change `FFMPEG_VERSION` and `FFMPEG_SHA256` in `docker/Dockerfile`, and the same line in `scripts/tests/fixtures/dockerfile-stages.txt`.
   Look for a changed licence, and update the version named here.
3. Trace the system calls of the new build (`strace -f`) and compare them with the pass-list in `crates/wardenlens-decode/src/launcher/sandbox.rs`.
4. Run `scripts/tests/docker.test.sh` and `scripts/docker-selftest`. The second one shows a call that the sandbox lacks, a way out of it, and the delay.
5. Build and deploy the image as usual. The service starts the new file with the next container.

**After a glibc advisory** the decoder needs a rebuild too, because the C library is inside the program: enter a new digest of the `rust` image in all its
`FROM` lines and in the fixture, build, and do steps 3 to 5.

## Host preparation (once)

Everything the service writes must belong to the service uid (default 10001; set `WARDENLENS_UID` / `WARDENLENS_GID` in `.env` to
run as another user, and use that uid below). The floor arithmetic relies on a non-root user (ADR 0005).

```sh
sudo install -d -o 10001 -g 10001 -m 0700 /srv/wardenlens/state        # index and vault: private
sudo install -d -o 10001 -g 10001 -m 0750 /srv/wardenlens/recordings   # hot root
sudo install -d -o 10001 -g 10001 -m 0750 /srv/wardenlens/archive      # mount point; the archive disk is mounted onto it
sudo install -d -o root  -g root  -m 0755 /etc/wardenlens
sudo install -m 0644 docs/config.docker.toml /etc/wardenlens/wardenlens.toml   # then edit it
cp docker/env.example .env                                              # then edit it; .env is git-ignored
```

### The key file

The vault key is a raw 32-byte file, outside every work tree, in a **key directory owned by the service uid with mode 0700**. Compose
delivers it as the secret `wardenlens_vault_key`, a read-only bind mount at `/run/secrets/wardenlens_vault_key`; the config's
`secrets.key_file` is that path. The entrypoint reads the path from the config (`wardenlens config check`), refuses a
`WARDENLENS_VAULT_KEY_FILE` that names another path, and runs `wardenlens vault check-key` on it before `serve`; a refusal is fatal.

The strict key check requires a regular file, **owned by the uid the container runs as**, with no group or other permission bits,
exactly 32 bytes. Compose in non-swarm mode does **not** change owner or mode (the `uid:` and `mode:` options are ignored), so the
host file must already be owned by the container uid with mode `0400` or `0600`. A file owned by someone else, or mode `0644`, makes
the container refuse to start. Do not pre-create an empty file: `secrets init` never overwrites an existing file and a zero-byte key
is refused.

The commands below run as the service uid **without a host account for it**: `sudo setpriv --reuid=10001 --regid=10001 --clear-groups ...`
(sudo's numeric-uid form does not work, because sudo refuses a uid that has no passwd entry). `sudo` resets the environment, so any variable
is passed with `sudo env NAME=value ... setpriv ...`. If you prefer a host account, `sudo useradd --system --uid 10001 --user-group
--no-create-home --shell /usr/sbin/nologin wardenlens` and `sudo -u wardenlens` work as well.

1. Stage a `wardenlens` binary on the host (glibc 2.36 or later, e.g. Ubuntu 24.04), taken from the image, in a private directory made
   with `mktemp -d` (never a fixed name in `/tmp`, which another local user could pre-create). It is opened up to `0755` so the service
   uid can read the files in it. Remove the directory when you are done.

   ```sh
   d=$(mktemp -d) && chmod 0755 "$d"
   docker create --name wl-bin wardenlens:local && docker cp wl-bin:/usr/local/bin/wardenlens "$d"/wardenlens && docker rm wl-bin
   ```

2. Create the key directory and generate the key **as the service uid**, with a config whose `secrets.key_file` is the host path
   (`secrets init` creates the file with mode 0600 and never overwrites one):

   ```sh
   sudo install -d -o 10001 -g 10001 -m 0700 /etc/wardenlens/key
   sed 's#/run/secrets/wardenlens_vault_key#/etc/wardenlens/key/vault.key#' docs/config.docker.toml > "$d"/host.toml
   chmod 0644 "$d"/host.toml
   sudo setpriv --reuid=10001 --regid=10001 --clear-groups "$d"/wardenlens --config "$d"/host.toml secrets init
   sudo setpriv --reuid=10001 --regid=10001 --clear-groups "$d"/wardenlens vault check-key /etc/wardenlens/key/vault.key   # what the entrypoint will run
   ```

   (Root alternative: create the file as root, then `chown 10001:10001` and `chmod 0400`.)

3. Keep a copy of the key in the password manager. `vault key export` prints it to a terminal, and it must be pointed at the deploy key
   (without the variable it would export the developer key of the account running it):

   ```sh
   sudo env WARDENLENS_VAULT=/srv/wardenlens/state/vault.db WARDENLENS_VAULT_KEY_FILE=/etc/wardenlens/key/vault.key \
       setpriv --reuid=10001 --regid=10001 --clear-groups "$d"/wardenlens vault key export
   ```

   The host path defaults to `/etc/wardenlens/key/vault.key`; override it with `WARDENLENS_KEY_FILE_HOST` in `.env`. It must never be
   inside the repository (`./secrets/` is refused; the key check also refuses a path inside a git work tree).

* **Exclude the key path (and the vault in the state directory) from backups.** A backup that holds the key and the vault gives no
  protection.
* **Rotation: stop, rekey, recreate.** `docker compose stop`, then run `rekey` **on the host as the service uid, on a terminal**, with the
  deploy paths (the vault is `vault.db` next to `database.path`):

  ```sh
  sudo env WARDENLENS_VAULT=/srv/wardenlens/state/vault.db WARDENLENS_VAULT_KEY_FILE=/etc/wardenlens/key/vault.key \
      setpriv --reuid=10001 --regid=10001 --clear-groups "$d"/wardenlens vault rekey
  docker compose up -d --force-recreate
  ```

  `rekey` takes a lock and creates `<key>.next` **in the key directory**, which is why that directory belongs to the service uid with
  mode 0700. It replaces the key file by rename, and a container keeps the old file mounted (the bind mount follows the old inode), so
  the container must be **recreated**, not just started. The container never rotates in place. The rotation procedure is exercised by
  the test `the_deploy_guide_key_procedure_yields_a_key_that_passes_check_key_and_rekeys` (temp paths and the current uid, because a test
  cannot switch uid unprivileged; everything else is the same command sequence).

## Configuration

`docs/config.docker.toml` is the config for the container (mounted read-only at `/etc/wardenlens/wardenlens.toml`):

* `api.listen = "0.0.0.0:8080"` with `api.allow_unspecified_bind = true`. On Docker's default bridge network the process has to
  listen on all container interfaces; this is safe only because compose publishes the port on **one host address**, set by
  `WARDENLENS_LAN_ADDR` (default `127.0.0.1`). The publish address is never `0.0.0.0` by default. The default reaches the UI from the
  host only. To reach it from other devices, set `WARDENLENS_LAN_ADDR` in `.env` to the host's LAN address (for example `192.0.2.10`) and
  see TLS: the listener is HTTPS only, the certificate must name that address or a host name that resolves to it, and `api.allowed_origins`
  must list the matching `https` origin.
* **Host networking and WS-Discovery.** WS-Discovery multicast does not cross the default bridge network. With `network_mode: host` the
  container shares the host's network, so you remove the `ports:` entry, give `api.listen` the host's own LAN address (not the wildcard)
  and leave `allow_unspecified_bind = false`: the API must not bind `0.0.0.0` then. That is a non-loopback listener like any other, so
  the TLS rules below apply unchanged (certificate and key files, a SAN naming that address, matching `allowed_origins`); there is no
  plain-HTTP option. The shipped `compose.yaml` does not use host networking and `scripts/tests/docker.test.sh` flags it there, so this is
  a change you make in your own copy. ADR 0009 section 8.8 (b) (host networking with a loopback `api.listen` behind `tailscale serve`)
  is not covered by this guide or by `compose.yaml`.
* The config is chosen with `WARDENLENS_CONFIG` (set in `compose.yaml`). The entrypoint refuses a `--config` in the container command, because
  it checks the key of the configured file and the exec'd command must use that same file.
* Paths are the in-container mount points: hot `/srv/wardenlens/hot`, archive `/srv/wardenlens/archive`, index and vault in
  `/var/lib/wardenlens` (not on a recordings volume).

## TLS

TLS is mandatory on every non-loopback listener (ADR 0009 section 8.1), and the container listens on `0.0.0.0` (see Configuration).
`docs/config.docker.toml` therefore sets `api.tls_cert_file = "/run/secrets/wardenlens_tls_cert"` and
`api.tls_key_file = "/run/secrets/wardenlens_tls_key"`, and `compose.yaml` delivers both as file secrets. Config load requires both
files to be set: without them the container exits with `invalid config: api.listen is not loopback and api.tls_cert_file /
api.tls_key_file are not both set`.

What `serve` does with them (ADR 0009 section 8, `crates/wardenlens-cli/src/wiring/tls.rs`):

* It loads both files **before it binds** and refuses to start when either is unusable; the error names the path and the rule, never
  the content. The key must be a regular file owned by the service uid with no group or other access (mode `0400` or `0600`); the
  certificate must be a regular file owned by the service uid (it may be world-readable); neither may be a symlink. The certificate
  file is at most 64 KiB (at most 4 certificates), the key file at most 16 KiB.
* The listener then serves **HTTPS only**: TLS 1.3, ALPN `h2` and `http/1.1`. There is no plain-HTTP port.
* The session routes see a TLS listener, so a browser login from a LAN address is accepted over https. (`check_head` in
  `crates/wardenlens-api/src/sessions/login.rs` refuses `403 insecure_transport` only when the listener has no TLS and the peer is not
  loopback; the `Origin` must still be listed in `api.allowed_origins`.) The session cookie is `Secure`.
* It re-reads both files on `SIGHUP` and when either file's fingerprint changes (checked every 60 s). A failed reload keeps the
  certificate in use and logs a warning. Open connections keep their certificate.
* The container healthcheck `wardenlens health` runs as the service user (`user:` in `compose.yaml`, default 10001) and probes the
  listener over TLS, pinned to the first certificate in `api.tls_cert_file` (no name or expiry check). After a certificate change it fails
  with `pinned leaf mismatch` until the server has reloaded, up to the 60 s poll; the compose healthcheck (30 s interval, 3 retries,
  90 s) is longer than that, so a rotation does not restart the container.

The host paths come from `.env`: `WARDENLENS_TLS_CERT_FILE_HOST` (default `/etc/wardenlens/tls/server.crt`, the certificate chain, leaf first)
and `WARDENLENS_TLS_KEY_FILE_HOST` (default `/etc/wardenlens/tls/server.key`, the private key). Like the vault key they stay outside every work
tree (never `./secrets/`) and out of backups, and like the vault key compose does not change their owner or mode: make them owned by the
container uid, the private key mode `0400`.

### A self-signed pair for a first local look

Put every name or address a browser will use for the HTTPS port in the subject alternative names: `localhost` and `127.0.0.1` for a look from the host,
and the LAN address or host name you publish on (`192.0.2.10` and `nvr.example` below are placeholders: replace them with yours).

```sh
d=$(mktemp -d)
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 365 \
    -subj "/CN=localhost" \
    -addext "subjectAltName=DNS:localhost,IP:127.0.0.1,DNS:nvr.example,IP:192.0.2.10" \
    -addext "basicConstraints=critical,CA:FALSE" -addext "extendedKeyUsage=serverAuth" \
    -keyout "$d"/server.key -out "$d"/server.crt
sudo install -d -o 10001 -g 10001 -m 0700 /etc/wardenlens/tls
sudo install -o 10001 -g 10001 -m 0444 "$d"/server.crt /etc/wardenlens/tls/server.crt
sudo install -o 10001 -g 10001 -m 0400 "$d"/server.key /etc/wardenlens/tls/server.key
rm -rf "$d"
```

Use the uid you set in `WARDENLENS_UID` if it is not 10001. Then set `api.allowed_origins` below, set `WARDENLENS_LAN_ADDR` in `.env` if
other devices should reach the UI, and `docker compose up -d`. Open `https://localhost:8080/` from the host, or
`https://192.0.2.10:8080/` (your address and the port in `WARDENLENS_API_PORT`) from another device.

**Browser warning.** A self-signed certificate is not signed by an authority the browser trusts, so the browser shows a full-page warning
("Your connection is not private", `NET::ERR_CERT_AUTHORITY_INVALID`) on the first visit. For a local look, accept it once for the name
you opened. Do not do this for a name other people use, and do not leave a self-signed certificate in a long-lived deployment: use a real
one.

The recipe gives a bare self-signed leaf, with `CA:FALSE` and `serverAuth` so it is at least a valid end-entity certificate. ADR 0009
section 8.4 recommends a local CA with a `CA:FALSE` leaf over a bare self-signed leaf (the CA key stays off the NVR host and the
browsers trust the CA once); task #329 brings that recipe to this guide.

### A real certificate

Obtain a certificate for the name browsers will use (for example `nvr.example`, from a public CA or your own CA that the browsers
trust), point `WARDENLENS_TLS_CERT_FILE_HOST` at the full chain (leaf first, then intermediates) and `WARDENLENS_TLS_KEY_FILE_HOST` at its
private key, both PEM, both owned by the container uid, the key mode `0400`. The certificate's subject alternative names must include the
host name (or address) in the URL.

**Renewal.** The server reloads on `SIGHUP` and within 60 s of a changed fingerprint (`dev`, `ino`, size, mtime, ctime) of either file
(ADR 0009 section 8.6). The files are single-file bind mounts, so a file replaced on the host by a rename (a new inode, which is what
a renewal tool does) is never seen by the running container, which keeps the old inode. After replacing a file, recreate the container
with `docker compose up -d --force-recreate`, as for a rotated vault key.

### `api.allowed_origins`

The login refuses a browser origin that is not listed (ADR 0009 section 4.2), and a wildcard listener needs at least one entry
(`docs/config.docker.toml` ships `https://nvr.example`, a placeholder: replace it). Each entry is `scheme://host[:port]` with the
port of the **published** address, no path and no trailing slash. At most 16 entries. Plain `http` is accepted as an origin for a
loopback host only.

```toml
# a look from the host with the self-signed pair
allowed_origins = ["https://localhost:8080", "https://127.0.0.1:8080"]
# a LAN address and a host name on the default published port
allowed_origins = ["https://192.0.2.10:8080", "https://nvr.example:8080"]
# a real name behind the https default port (published as 443)
allowed_origins = ["https://nvr.example"]
```

(An origin without a port means the scheme's default port, 443 for `https`.)

**Add an address for a phone.** The address the phone opens must be in the list, exactly as the browser's address bar shows it, without the
path: a phone that opens `https://192.0.2.10:8080/live` needs `https://192.0.2.10:8080`, also when the host name is already in the list.

1. Add the address to `allowed_origins`. It must be `https`.
2. The certificate must name the same host name or address (see above), and the phone must accept the certificate.
3. Restart the container (`docker compose restart wardenlens`): the list is read at start only.

On an address that is not in the list the login page says "The server did not accept this address or this browser", and the service logs

```text
WARN ... login refused before the password check (sampled) peer=192.0.2.30 reason=Origin origin="https://192.0.2.10:8080"
```

`origin` is the address to add, if it is yours. `"null"` is no address and cannot be added: the browser hid the address (reload the page to get the
current version, then try another browser). Without quotes it is a word: `absent`, `several` or `unreadable`. The other values of `reason` are
`Transport` (plain HTTP from another host), `ContentType`, `Length`, `TooLarge`, `BodyTimeout`, `BodyBroken` and `BodyNotALogin`: something other
than the address was wrong with the request. The first refused origin after a start is logged and then one in 64, so restart before
you try again if the line is missing; the other reasons together have a count of their own. A wrong name or password is the line `login failed (sampled)`, with a count of its own.

### Upgrading a deployment from before ADR 0009

A deployment whose `/etc/wardenlens/wardenlens.toml` was copied before ADR 0009 has no TLS keys and no origins, and the current image
refuses to start with it. Before `docker compose up -d` with the new image:

1. Create the certificate and key as above and set the two `WARDENLENS_TLS_*_FILE_HOST` variables in `.env` if you use other paths.
2. Add to the `[api]` table of your config: `tls_cert_file = "/run/secrets/wardenlens_tls_cert"`,
   `tls_key_file = "/run/secrets/wardenlens_tls_key"` and an `allowed_origins` list as above. Compare it with `docs/config.docker.toml`.
3. Pull the new `compose.yaml` (it declares the two secrets). `scripts/tests/docker.test.sh` fails when a `/run/secrets/...` path
   in `docs/config.docker.toml` or in `compose.yaml` is not a declared and mounted secret, so the two cannot drift apart again.
4. The port is now HTTPS: browsers and scripts that used `http://` on the published port need `https://`.

## Users, and the way back in

The first admin is made on the host: `docker compose run --rm wardenlens user add <name> --role admin`. All `user` commands also work while the service
runs (`docker compose exec wardenlens wardenlens user ...`), and without any admin. Open video of a user whose logins ended stops within about 30 s.

From then on an admin needs no shell: Settings, "Manage users" adds, disables and deletes users, gives another role and makes a new password. The new
password is shown once; without HTTPS the browser does not let the page copy it, so the page selects it for a copy by hand. The table below is for when
no admin can sign in.

| what happened | command |
|---|---|
| a password is forgotten | `user passwd <name>`: asks for the new one and ends the logins of that user. A name that is locked after too many failed logins stays locked with the new password too: wait 15 minutes, or restart the service |
| a user must change a generated password | nothing: after the login the page asks for a new password and shows nothing else until it is set. `user passwd <name>` on the host sets a password that counts at once |
| an admin is disabled | `user enable <name>`: the old password works again; use `user passwd <name>` too if it may be known to others |
| no admin is left | `user list`, then `user role <name> admin` for a user that exists, or `user add <name> --role admin`. If the list shows the user as disabled, also `user enable <name>`: a role alone lets nobody in |
| somebody has to go at once | `user disable <name>`, or `user delete <name>` |

`user disable`, `user delete` and `user role` refuse to take away the last active admin (exit code 5). Make another admin first. With `--force` they do it anyway; then only the host can manage users.
Do not run these commands while an old state directory is being put back; check with `user list` afterwards.

## How long a login lasts

A browser stays logged in while it is used at least once every 400 days, the longest time a browser keeps a cookie (ADR 0020 section 1). Two keys
of `[auth]` shorten that; `serve` logs both at start.

| key | default | range | a session ends |
|---|---|---|---|
| `session_idle_secs` | 34560000 (400 days) | 600 to 34560000 | when nobody used it for this long |
| `session_absolute_secs` | 0 (none) | 0, or 3600 to 34560000 | this long after the login, also when it is used |

* `session_idle_secs` must not exceed a non-zero `session_absolute_secs`. If only `session_absolute_secs` is set, it is also the idle time.
* A shorter value works from the next start on, also for the logins that exist. A longer one counts for a login from its next use on.
* A user has at most 8 logins. A ninth ends the one that was not used for the longest time.
* A new password, `user disable`, `user delete` and a change with `user role` end all logins of that user. Open video ends within about 30 s.

### Updating from a version with a 12 h login

Before, a login ended after 12 h without use and after 7 days at the latest.

**Check the clock of the host first** (`timedatectl`). If it is behind at the first start, logins that had already ended stay and can be used again.

* **Neither key is set:** nothing to do. Logins that still worked go on and last 400 days from their next use. A login that had already ended stays ended.
  A device that was not used since the update can be logged out once by a later restart. That is on purpose: its 12 h are over.
* **One or both keys are set:** they keep their meaning, also when the values are the old defaults (43200 and 604800). With only `session_idle_secs` set, the old limit of
  7 days is gone; set `session_absolute_secs = 604800` to keep it.
* **To change the keys at the update:** start the new version once with the old lines, or with neither key if none was set. **Only then** set new values, or remove the lines to
  get the 400 days, and restart. If the first start already has other values, logins that had already ended can come back.
* **After the lines are removed,** a device that was not used in the 12 h before that restart may have to log in once more. This happens to logins whose end was exactly 7 days after
  the login: they look like logins of the old version. It can happen when either key was 604800.

### Going back a version

**The index comes first.** An update can change the index so that older versions do not take it any more, as the one with the motion settings (schema version 9), the one with the mark "must change the
password" (schema version 10) and the one with the areas that are not watched (schema version 11) do. An older version then stops with `index schema version 11 is newer than the supported 10` and changes nothing. Going back from there needs the copy of the state directory from before the update: stop the service, put the
copy in place, and read "After restoring an old index" before the start. Do not delete the index. Without such a change, the index can stay as it is, with three exceptions.

**Events of our own motion detection.** Once the index has an event that Wardenlens' own analysis raised (source `analysis`), a version from before that source cannot read it, although the
schema version is the same. The copy of the state directory from before the update is then the way back too, as above.

**What the cameras have learned.** Since the change of #917 the places with usual motion are stored in a new form. A version from before it starts and records as usual, but cannot read them. It logs
`the stored motion mask cannot be used; the camera learns again` for each camera and overwrites them at its next save, after 5 minutes to an hour of video. Until it has learned again, often for one to four days,
**more events are shown**; no real event is hidden by this. The areas that you drew, the recordings and the events stay. To keep what was learned, put back the copy of the state directory from before the update,
as above; what the index got since then is lost with that. Updating again later needs no step: the new version reads the old form.

**The areas of the motion mask.** Since the change of #920 the service stores the areas of a camera also when it has learned a new place, not only when somebody draws one. A version from before it cannot read
them. It logs `the areas drawn by hand cannot be read` and hides **nothing** for such a camera, even if nobody drew any, until you update again. If you want to stay on the old version, use
`camera learn-again` and restart the service: this deletes the areas and what was learned. No real event is hidden by this.

Without a copy, the index can be turned back one version at a time. `sqlite3 index.db 'PRAGMA user_version'` prints the version it has; use only the block for that version. Do it with the service
stopped, as the owner of the file, and **with `-bail`**: without it `sqlite3` goes on after an error and can store the wrong version, and then no version opens the index.

**From 11 to 10.** Events that were hidden because they moved only in an area that is not watched are shown again, and no longer deleted after the 20 newest. The older version cannot read the areas
of a camera that has such an area: it logs `the areas drawn by hand cannot be read` and hides nothing for it, until you update again or use `camera learn-again`. The areas stay stored.

```sh
sqlite3 -bail index.db <<'SQL'
BEGIN;
UPDATE events SET verdict = 0, filter_reason = NULL WHERE filter_reason = 5;
PRAGMA user_version = 10;
COMMIT;
SQL
```

**From 10 to 9.** Users, passwords, roles and logins stay. Only the mark is lost: a user with a generated password no longer has to change it, and who has seen that password can go on using it.

```sh
sqlite3 -bail index.db <<'SQL'
BEGIN;
ALTER TABLE users DROP COLUMN must_change_password;
PRAGMA user_version = 9;
COMMIT;
SQL
```

**From 9 to 8.** Only the motion settings are lost.

```sh
sqlite3 -bail index.db <<'SQL'
BEGIN;
ALTER TABLE cameras DROP COLUMN motion_detect;
ALTER TABLE cameras DROP COLUMN motion_method;
ALTER TABLE cameras DROP COLUMN motion_sensitivity;
ALTER TABLE cameras DROP COLUMN motion_device;
PRAGMA user_version = 8;
COMMIT;
SQL
```

For the logins:

1. Remove `session_absolute_secs = 0` and any `session_idle_secs` above 604800 or `session_absolute_secs` above 2592000 from the config. The previous version refuses to start with
   them. It also refuses `session_absolute_secs` below 43200 without a `session_idle_secs`.
2. Start the previous version. It reads the logins of the new one, but it does not move their end:
   * **`session_idle_secs` was not set:** its 12 h without use end them, not its 7 days. Such a login can go on for up to 400 days while it is used.
   * **`session_idle_secs` was set:** each login ends once, also when it is in use, at the latest that long after its last use in the new version. Then people log in again.

   To end them all, stop the service and give every user a new password, as in step 3 below.

### After restoring an old index

An old copy of the index brings back what was ended or changed since: logins, now with up to 400 days, old passwords, old roles, disabled or deleted users and revoked tokens. Do this **before the
restored service starts**. The service is stopped, so each command runs in a container of its own, with the volumes and the config of the service:

1. `docker compose run --rm wardenlens user list` shows every user and role.
2. For who should not be there: `docker compose run --rm wardenlens user disable <name>`, or `user delete <name>`. For a wrong role: `user role <name> <viewer|admin>`.
   If this is the last active admin, the command is refused: first give the right person the role `admin`, or `user enable` them.
3. `docker compose run --rm wardenlens user passwd <name>` for every user that is left. It asks for the new password and ends the logins of that user.
4. `docker compose run --rm wardenlens token list`, then `token revoke <id>` in the same form for what should not be there.
5. `docker compose up -d`.

### The web login answers 503 after a start

If `serve` cannot apply the limits to the stored logins, it switches the web login off, because a login past its limit could still work. Recording and the API with tokens go on. The
log has one line "session routes are disabled" with the reason:

| reason | meaning | do |
|---|---|---|
| `sessions_busy` | another program held the index for longer than 5 s | end that program, then restart the service |
| `sessions_not_updated` | the index could not be changed, for example because its disk is full | free space or repair the disk, then restart the service |

`serve` does not try again by itself: `docker compose restart wardenlens`.

## Volumes

| host (env var, default) | container | notes |
|---|---|---|
| `WARDENLENS_HOT_HOST`, `/srv/wardenlens/recordings` | `/srv/wardenlens/hot` | hot tier (SSD) |
| `WARDENLENS_ARCHIVE_HOST`, `/srv/wardenlens/archive` | `/srv/wardenlens/archive` | archive tier (HDD), `rslave` propagation |
| `WARDENLENS_STATE_HOST`, `/srv/wardenlens/state` | `/var/lib/wardenlens` | index, vault; mode 0700, owned by the uid |
| `WARDENLENS_CONFIG_HOST`, `/etc/wardenlens/wardenlens.toml` | `/etc/wardenlens/wardenlens.toml` | read-only |

### The archive mount

The archive must be a **separate filesystem** from the hot root (the directory created above is the mount point: mount the archive disk
onto it) and must carry the marker file `.wardenlens-archive` (a regular file in its root, owned by the service uid), or the service starts in `archive_unavailable` mode and keeps everything on the hot tier.
Create the marker once on the mounted archive: `sudo install -o 10001 -g 10001 -m 0644 /dev/null /srv/wardenlens/archive/.wardenlens-archive`
(the `wardenlens storage mark-archive` subcommand named in ADR 0005 does not exist yet).

The archive bind uses `rslave` propagation, so a disk mounted **after** the container started becomes visible (the host mount must be on a shared
or rshared mount point; systemd hosts default to shared). If you prefer, start the container after the archive is mounted
(`RequiresMountsFor=` in a unit, or `depends_on` in your orchestration).

**Unmounting the archive:** the service holds a directory handle on it. Stop the service first (`docker compose stop`), then unmount.
Unmounting under a running service leaves it holding the old directory and it reports the archive unavailable.

## Run

```sh
docker compose build
docker compose up -d
docker compose ps            # the health column turns "healthy" after the start period
docker compose exec wardenlens nvidia-smi   # the GPU is reserved (needs the NVIDIA container toolkit)
docker compose logs wardenlens
docker compose down
```

* **GPU.** `compose.yaml` reserves all NVIDIA GPUs (`deploy.resources.reservations.devices`). Phase 1 does not use the GPU in code.
* **Healthcheck.** `wardenlens health` reads the config, sends `GET /api/v1/health` (no token) to `api.listen` (loopback when the
  address is unspecified) with a 3 s deadline and exits 0 only on `200`.
* **Limits.** `ulimits.nofile` is 65536 and `pids_limit` 2048 (see The video decoder); Docker logs rotate at `10m` x 3 files (`logging.options`), so a flood of rejected requests
  cannot fill the disk with logs.
* **Hardening.** Read-only root filesystem, all capabilities dropped, `no-new-privileges`, `tmpfs` at `/tmp`. The default Docker seccomp
  profile allows `openat2` and `renameat2`, and the host kernel must be 5.6 or later (6.12 for the video analysis, see The video decoder).
* `restart: unless-stopped`, and `stop_grace_period: 15s`: on SIGTERM `serve` flushes the open segments and exits within 10 s, so Docker's
  default 10 s grace would SIGKILL it at the edge.

## Runtime self-test

`scripts/docker-selftest` builds the `selftest` target and runs the `wardenlens-fsutil` tests inside the image under the container
runtime's seccomp profile, on a bind-mounted directory: `openat2` refusing `..` and symlinks, and `renameat2(RENAME_NOREPLACE)` on that
filesystem. Then it runs the decoder in the image as the service uid, with the read-only file system, dropped capabilities, `no-new-privileges` and
`pids_limit` of `compose.yaml`, without network and GPU: good and damaged synthetic video through the real `wardenlens decode-child`, two programs that
try every way out of the sandbox, and the refusal of root. It also prints how far the decoder is behind live video at 5, 15 and 25 pictures per second.
It needs a host kernel of 6.12 or later. It prints one line per check and exits with 0 only if all of them ran and passed; it removes only the image that
it built. Run it after changing the base image, ffmpeg, the sandbox, the Docker version, the kernel or the seccomp profile.
`scripts/tests/docker.test.sh` (part of `scripts/gate`) checks the static properties: the ignore files, digest pins, a non-root numeric user, no `curl`, and the compose settings.
It compares `compose.yaml` and the stages of the Dockerfile that build and hold the service and the decoder line for line with two files in
`scripts/tests/fixtures/`, so a change there is made in both places. Both files are plain ASCII without tabs.

Building the image in CI needs a workflow change, which is human-only and a separate chore.
