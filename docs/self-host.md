# Run the server yourself

`state serve --cloud` is a multi-workspace server: one process holds many workspaces, each with its own single writer. This page covers running it in Docker, with Postgres, behind HTTPS, with Google sign-in, on a single VM, and how to upgrade and back it up. Machines connect to it as described in [Connect machines](connect.md); every variable is listed in [Configuration](configuration.md); the trust model is in [Security and data](security.md).

## Docker, one container, SQLite

```bash
docker build -t state .
docker run -d -p 8080:8080 -v state-data:/data -e STATE_PUBLIC_URL=https://state.example.com state
docker exec <container> state cloud init my-team
```

The image runs `state serve --cloud` as a non-root user with `STATE_DIR=/data` and `PORT=8080`,
and has a health check on `/healthz`. `STATE_PUBLIC_URL` is the address people and machines use;
the server puts it into the links and commands it prints.

`cloud init` prints the workspace id, an admin token, a dashboard link with the token in the
`#fragment` (the fragment is not sent to the server: the page swaps it for an HttpOnly cookie),
a template for the edge command, and the remote MCP address.

## Docker Compose with Postgres

```bash
docker compose up -d
docker compose exec state state cloud init my-team
```

The compose file starts Postgres 17 and the server with `DATABASE_URL` pointing at it. Change
the example password (`change-me`) and `STATE_PUBLIC_URL` before using it for real.

## Requirements for any host

The same list applies to Fly.io, Render, Railway, a VPS or Kubernetes.

- **Exactly one instance.** Each workspace has one writer. If two instances briefly run during a
  deploy, the second takes over the workspace (an epoch in Postgres) and the first stops
  writing. The log does not fork. In Kubernetes this is a StatefulSet with `replicas: 1`.
- **A persistent disk** for `/data` (SQLite) or `DATABASE_URL` (Postgres). With Postgres the disk
  is needed only for local files such as `traces.db`.
- **Long connections.** The edge holds a 25 s long-poll and the dashboard holds SSE. The proxy
  timeout must be at least 60 s, and the proxy must not buffer the stream.
- **CPU always on.** Background threads write to Postgres after the reply to the client.
- **HTTPS in front.** The platform or a proxy terminates TLS. The session cookie gets `Secure`
  from `X-Forwarded-Proto: https`; set `STATE_COOKIE_SECURE=1` to force it.

## Workspaces and tokens

Run these on the server, with the same `STATE_DIR` and `DATABASE_URL` as the running server:

```bash
state cloud init my-team                  # create a workspace, print its admin token and links
state cloud token my-team laptop operator # make a token: role is agent (default), operator or admin
state cloud list                          # id and name of every workspace
```

Roles are explained in [Security and data](security.md). The token name becomes the machine
name. A token is shown once; only its SHA-256 hash is stored.

Workspaces can also be created over HTTP with `POST /v1/workspaces`, which is closed unless you
set `STATE_SIGNUP=open` (anyone may create one) or `STATE_ADMIN_KEY` (at least 16 characters; send
it as `Authorization: Bearer <key>`). With Google sign-in enabled, signed-in people create their
own workspaces on the `/app` page (up to 20 each) and become its admin.

## Google sign-in

With Firebase Auth the server gets a site: a landing page at `/`, the workspaces page at `/app`,
machine confirmation at `/device` (what `state login` opens), and cookie sessions for people.
Enable it with these variables:

```bash
STATE_FIREBASE_PROJECT=my-firebase-project
STATE_FIREBASE_API_KEY=AIza…                  # the project's public web API key
STATE_PUBLIC_URL=https://state.example.com    # this domain must be in Authorized domains
# optional, default <project>.firebaseapp.com
STATE_FIREBASE_AUTH_DOMAIN=…
```

Setup in the Firebase console: create a project, turn on the Google provider under
Authentication, add your server's domain to Authorized domains, and copy the web API key from the
project settings. To offer "Sign in with GitHub" too, create an OAuth App on GitHub (Settings →
Developer settings → OAuth Apps) with the callback URL the Firebase console shows for the GitHub
provider, and turn that provider on with the app's client ID and secret. A GitHub account whose
email Firebase cannot vouch for gets a confirmation link first; the button only fails with a
message when the provider is off. The server checks the signature of the Firebase ID token itself (Google's
published keys, audience and issuer) and issues its own HttpOnly cookie for 30 days, so no
Firebase SDK is needed on the server. People whose email is not verified are refused. Without
`STATE_FIREBASE_PROJECT`, sign-in is off and `state login` is unavailable: use
`state cloud token` and `state join`.

The server also serves `/install.sh` (an install script), `/llms.txt` (setup instructions for
agents) and `/dl/<file>` (prebuilt binaries it carries in `STATE_DIST`, default
`/opt/state/dist`).

## A single VM

[deploy/gce-startup.sh](../deploy/gce-startup.sh) is a startup script for one small VM (1 GB is
enough; the script adds a swap file). On every boot it installs Docker, pulls the image, runs
State with SQLite on the VM disk (`/var/lib/state`) and puts Caddy in front of it for automatic
HTTPS. It reads its settings from instance metadata:

| Metadata key | Meaning |
|---|---|
| `state-image` | container image to run |
| `state-domain` | public hostname (DNS must point at the VM) |
| `state-firebase-key` | optional: public Firebase web API key |
| `state-firebase-project` | optional: Firebase project id |

The script is written for Google Compute Engine and Artifact Registry (it uses the metadata
server and `gcloud`), but the shape (one container, one disk, Caddy with `flush_interval -1`)
works on any VM.

## Upgrading

Build or pull the new image and replace the container, keeping the volume (or the same
`DATABASE_URL`). On a stop signal the server saves snapshots of the open workspaces, then exits;
the container uses `tini` so that signal arrives. If two instances overlap during the swap, the
epoch fence stops the old writer instead of forking the log. With Compose:
`docker compose up -d --build`.

On the single VM, from any machine with Docker and `gcloud`, in a checkout of the release
(`--platform` matters on a Mac: the VM runs x86-64):

```bash
IMAGE=europe-west4-docker.pkg.dev/PROJECT/state/state:v0.4.0
mkdir -p dist && docker build --platform linux/amd64 -t "$IMAGE" . && docker push "$IMAGE"
gcloud compute instances add-metadata INSTANCE --zone ZONE --project PROJECT --metadata state-image="$IMAGE"
gcloud compute instances reset INSTANCE --zone ZONE --project PROJECT
```

The old container answers until the new image is there. `release` in the health answer says which version runs:

```bash
curl -s https://state.example.com/healthz
```

Upgrade the server first, then the machines: old machines work with a new server, but what a new version repairs
on the server is missing for a new machine until its server has it. What sessions that ended more than 7 days ago
left behind leaves the working state (the log keeps it); `STATE_KEEP_DAYS` changes that.

## Backups

- **SQLite:** everything is under `STATE_DIR`: `accounts.db`, and `ws/<id>/state.db` for each
  workspace (see [Configuration](configuration.md)). Copy the directory with the server stopped,
  or use `sqlite3 FILE ".backup DEST"` on each database while it runs.
- **Postgres:** back up the database with `pg_dump` or your provider's snapshots. The logs of
  all workspaces and the accounts live there, in tables prefixed `state_`.

After a restore the workspace is as it was at the backup: what the team recorded later is gone from
the server. The machines notice by themselves, whether they were running or not: they take the
server's state, introduce their sessions again and send what still waits in their outboxes. Locks
and tasks taken after the backup have to be taken again. The agents are not told: an id that one remembers from before
(a task `t1a`, a decision) may be another one's now, so start the agents anew after a restore.

### Damaged files

State starts with what it can read and says what is missing: in its log, in the health answer
(`problems`), on the dashboard and, on a machine, in `state status`. It never deletes or overwrites a
damaged file.

- **`state.db`:** what is whole goes into a new file, and the damaged one stays beside it as
  `state.db.damaged-<time>`. What the lost events recorded (a lock, a task, a decision) may be
  missing. A backup from before the damage has them, but not what came after it: compare before you
  restore. When nothing in the file can be read, or the disk has no room for the new one, State does
  not start (a server: does not open that workspace), says which it is and leaves the file as it is.

- **A machine's copy** of a workspace (`~/.state/edge/`) is made again from the server.
- **`outbox.db`**, the steps that wait for the server: those that can be read are sent.
- **`traces.db`**, the history of tool calls, begins anew. Nothing else needs it.

Machines keep their own state: an edge has its own copy under `~/.state/edge/`, and the code
itself lives in git.

## Scaling notes

One workspace on one core handles tens of thousands of events per second, so the network is
likely to be the limit first. One instance serves many workspaces. When one instance is no
longer enough, the plan is to shard workspaces across instances (workspace to instance by hash);
the epoch fence already protects against two writers, but sharding is not built.
