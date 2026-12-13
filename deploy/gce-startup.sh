#!/bin/bash
# Startup script for a single Compute Engine VM running State behind Caddy (automatic HTTPS).
# Runs on every boot. Settings come from instance metadata:
#   state-image         container image to run
#   state-domain        public hostname (DNS must point at this VM)
#   state-firebase-key  public Firebase web API key (optional: enables Google sign-in)
#   state-firebase-project
set -u
md() { curl -sf -H Metadata-Flavor:Google "http://metadata.google.internal/computeMetadata/v1/instance/attributes/$1"; }
IMG=$(md state-image); DOMAIN=$(md state-domain); FBKEY=$(md state-firebase-key || true); FBPROJ=$(md state-firebase-project || true)

# a 1 GB machine: give it some swap
if [ ! -f /swapfile ]; then
  fallocate -l 1G /swapfile && chmod 600 /swapfile && mkswap /swapfile && swapon /swapfile && echo '/swapfile none swap sw 0 0' >> /etc/fstab
fi
command -v docker >/dev/null || { apt-get update -q && apt-get install -yq docker.io; }
systemctl enable --now docker
gcloud auth configure-docker "${IMG%%/*}" --quiet

mkdir -p /var/lib/state /var/lib/caddy/data
chown 10001 /var/lib/state
docker network create state 2>/dev/null || true
until docker pull "$IMG"; do sleep 30; done

docker rm -f state caddy 2>/dev/null || true
docker run -d --name state --restart=always --network state -v /var/lib/state:/data \
  -e STATE_PUBLIC_URL="https://$DOMAIN" -e STATE_COOKIE_SECURE=1 \
  ${FBPROJ:+-e STATE_FIREBASE_PROJECT="$FBPROJ"} ${FBKEY:+-e STATE_FIREBASE_API_KEY="$FBKEY"} \
  "$IMG"

cat > /var/lib/caddy/Caddyfile <<CADDY
$DOMAIN {
  encode gzip
  reverse_proxy state:8080 {
    flush_interval -1
  }
}
CADDY
docker run -d --name caddy --restart=always --network state -p 80:80 -p 443:443 \
  -v /var/lib/caddy/Caddyfile:/etc/caddy/Caddyfile:ro -v /var/lib/caddy/data:/data caddy:2
