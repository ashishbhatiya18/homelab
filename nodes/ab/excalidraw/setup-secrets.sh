#!/bin/sh
# One-time setup for Excaliself on node ab: creates the `excaliself` role and
# database on the shared postgres and writes secrets/excalidraw.env with fresh
# random values. Nothing is printed. Run from the Mac:
#   ssh dietpi-l 'sh -s' < nodes/ab/excalidraw/setup-secrets.sh
set -eu
umask 077
F=/home/dietpi/localstack/secrets/excalidraw.env
if [ -e "$F" ]; then
  echo "$F already exists; not touching it." >&2
  exit 1
fi
PW=$(openssl rand -hex 24)
AUTH=$(openssl rand -hex 32)
docker exec -i postgres psql -q -v ON_ERROR_STOP=1 -U postgres -d postgres <<SQL
CREATE ROLE excaliself LOGIN PASSWORD '$PW';
CREATE DATABASE excaliself OWNER excaliself;
SQL
printf "DATABASE_URL='postgres://excaliself:%s@postgres:5432/excaliself?sslmode=disable'\nBETTER_AUTH_SECRET='%s'\n" "$PW" "$AUTH" > "$F"
chmod 600 "$F"
echo "Created role and database excaliself, and $F"
