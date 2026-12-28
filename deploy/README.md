# Running the server

Needs Docker, 1.7 GB of memory, a domain that points here, and a VPN. Say So's dashboard has no login, so it listens only on
the address you give as `PRIVATE_ADDRESS`. Nothing but ports 80 and 443 has to be open to the internet.

1. Put your domain in `caddy.json` in place of `reports.example.org`.
2. Write `.env` next to it:

   ```sh
   PRIVATE_ADDRESS=10.0.0.1       # this server's address in your VPN
   POSTGRES_PASSWORD=...          # openssl rand -hex 32
   SECRET_KEY=...                 # openssl rand -hex 32
   ```
3. `docker compose up -d --build`, then `docker compose exec glitchtip ./manage.py createsuperuser` for GlitchTip's first user.
4. Announce each release of an app before it is out, with the names of its features. Until then its counts are listed under
   "other", and its reports wait in the app:

   ```sh
   curl -X PUT http://10.0.0.1:8081/releases/example/1.4.0 -H 'Content-Type: application/json' -d '{"features":["scan","export"]}'
   ```

The dashboard is at `http://10.0.0.1:8081`, GlitchTip at `http://10.0.0.1:8000`.

**Addresses of senders** are never stored. `caddy.json` keeps no access log and leaves out the log of failed requests, which would name them.

**Images** build for amd64 and arm64: `docker buildx build --platform linux/amd64,linux/arm64 ../server`.
