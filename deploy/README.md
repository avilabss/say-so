# Running the server

Needs Docker with Compose, 1.7 GB of memory, a domain that points here, and a VPN. Works on amd64 and arm64. Say So's dashboard has no login,
so it listens only on the address you give as `PRIVATE_ADDRESS`. Nothing but ports 80 and 443 has to be open to the internet.
Keep a proxy in front of the server's own port 8080: it counts senders by the address that the proxy adds.

## Starting it

1. **Your domain:** put it in [`caddy.json`](caddy.json) in place of `reports.example.org`. Caddy gets the certificate by itself.
2. **A key for the backups,** made on another computer with [`age-keygen -o say-so.key`](https://age-encryption.org). It prints the public half.
   Keep the file away from the server: without it no backup can be read, and nobody else can read one.
3. **The settings:** write `.env` next to `compose.yml` and `chmod 600` it. The first five are needed.

   ```sh
   PRIVATE_ADDRESS=10.0.0.1       # this server's address in your VPN
   POSTGRES_PASSWORD=...          # openssl rand -hex 32
   SECRET_KEY=...                 # openssl rand -hex 32, for GlitchTip's sessions
   GLITCHTIP_KEY=...              # openssl rand -hex 16, lets Say So hand reports to GlitchTip
   BACKUP_KEY=age1...             # the public half from step 2
   ```
4. **After a restart** the VPN can come up later than Docker, which then can't open the private ports and leaves Say So stopped. Allow it to
   open them before the address is there: `echo net.ipv4.ip_nonlocal_bind=1 | sudo tee /etc/sysctl.d/90-say-so.conf && sudo sysctl --system`
5. **Start,** and make GlitchTip's first user. It needs about a minute before that:

   ```sh
   docker compose up -d --build
   docker compose exec glitchtip ./manage.py createsuperuser
   docker compose exec -T glitchtip ./manage.py shell < glitchtip.py
   ```

The dashboard is at `http://10.0.0.1:8081`, GlitchTip at `http://10.0.0.1:8000`. In red at the top, the dashboard says what doesn't work.

GlitchTip answers only to that address. If you open it by a name, add the name to `.env`: `GLITCHTIP_HOSTS=glitchtip.example.org`, several
with commas between them.

`--build` compiles Say So, which takes a few minutes and more memory than running it. Images made elsewhere come with `docker load`, and then it is
`docker compose up -d --no-build`:

```sh
docker buildx build --platform linux/arm64 -t say-so-server ../server
docker buildx build --platform linux/arm64 -t say-so-backup backup
docker save say-so-server say-so-backup | gzip > images.tar.gz
```

## Updating

```sh
git pull && docker compose build
docker compose exec backup sh -c 'du -ch /data/say-so.db*'
df -h
```

A new version may have to change the database at its first start. That needs free space of six times its size for a moment, besides the room for two
more backups.

If you use [GitHub](#github), take its lines out of `.env` now. The new version could otherwise open issues before there is a backup that knows
them, and issues can't be taken back. Then:

```sh
docker compose stop caddy &&
    docker compose run --rm --no-deps backup sh -c 'backup && cp "/backups/$(date -u +%F).tar.age" /backups/before-update.tar.age' &&
    docker compose up -d &&
    curl -fs --max-time 5 --retry 120 --retry-delay 5 --retry-all-errors -o /dev/null "http://$(docker compose port say-so 8081)" &&
    docker compose exec backup backup
```

While Caddy is stopped nothing comes in, so the first backup has everything, and apps send their reports later. `curl` waits for the changed
database: 120 times 5 seconds, or up to 20 minutes if the server is there but doesn't answer. A database of 400 MB took a minute and a half. The
second backup is for any later restore. Once it is there, read what [GitHub](#github) says about what becomes public, put the lines back and run
`docker compose up -d`.

The steps stop at the first that fails:

- **Before `up -d`** nothing has changed. `docker compose start caddy` goes on with the old version.
- **From `up -d` on,** `docker compose ps -a` and `docker compose logs say-so` tell why. The database is changed as a whole or not at all, so
  remove the cause and run the steps from `up -d` again.

**To go back,** `git checkout` the commit from before, which `git pull` named. Without the lines for GitHub in `.env`:

```sh
docker compose up -d --build
```

The database stays changed. So far there is one such change, to version 1 (`pragma user_version`), and a server from before it still works with that
for a while: it takes, shows and deletes counts and reports, and a newer one then goes on with all of them. But it can't note which issues it opens,
and what it deletes can still be read in the file until the space is used again.

**To undo the change itself** you need the first backup, and what came in since is lost. First see that the backup can be read, on the computer with
the key: `age -d -i say-so.key before-update.tar.age | tar -tz`. Then `docker compose down -v` deletes the databases, the symbols and Caddy's
certificate, which it gets again by itself, and [restore](#backups) brings the rest back. That backup is deleted after a week like the others.

## With each release of an app

First its symbols, then announce it, both before anyone has it. The features are the names that the app counts.

```sh
curl -T libexample.so http://10.0.0.1:8081/symbols/example/1.4.0/412       # app, version, build
curl -X PUT http://10.0.0.1:8081/releases/example/1.4.0 -H 'Content-Type: application/json' -d '{"features":["scan","export"]}'
```

| System | Upload |
|---|---|
| Android | the library before Gradle strips it, and `mapping.txt` of R8 |
| iPhone, iPad, Mac | the file in `Example.app.dSYM/Contents/Resources/DWARF` |
| Windows | the `.pdb` of the program and of each library |
| Linux | the program before it is stripped |

Upload them for each app, also those of a library that two apps share: a report finds only the symbols of its own app. The answer names what
was found, or says why a file is of no use. Until its symbols are here, a report waits, for a week at most. Until its version is announced,
counts are listed under "other" and reports wait in the app.

A file is read in memory: one of 20 MB took 40 MB, one of 120 MB with all debug information 205. For larger ones, raise the `mem_limit` of `say-so`.

## GitHub

Optional. [Register a GitHub App](https://github.com/settings/apps/new) with the webhook off and one permission, *Issues: Read and write*. Generate
a private key, install the app on the repositories it may write to, and add this to `.env`:

```sh
SAY_SO_GITHUB_APP=Iv23...                                # its client ID
SAY_SO_GITHUB_KEY="-----BEGIN RSA PRIVATE KEY-----
...
-----END RSA PRIVATE KEY-----"
SAY_SO_GITHUB_ISSUES=example=me/example,other=me/other   # one repository for each app. It can be public, and apps can share it
```

`docker compose up -d` applies it. Every five minutes, each problem in your own code that has no issue gets one, at most 10 a day for each app.
The rest wait for the next days, the most reported first.

What people write themselves is on the dashboard only. After midnight UTC each such report gets an issue in the same repository, at most 5
of those 10. It says that someone reported a problem, the version, the system and the day. Enter the issue's number on the dashboard, under
"What people wrote", to read the text. Don't quote it in the issue: the app promises that only you read it.

Each issue ends with a hidden line, `<!-- say-so ... -->`. Leave it as it is: after a restored backup, it alone tells what the issue is about.

## Backups

Every night at 3:00 UTC both databases and the symbols go into `backups/`, encrypted, and stay for a week. Have another machine fetch them, as they
don't help when this one is gone.

A report is deleted here after 90 days, but stays in the backups that were made before. So have that machine delete each copy too, at an age that
you choose, and say both in your privacy policy. If it deletes them when they are 14 days old, that is: "deleted after 90 days, and from backups
within two more weeks".

```sh
rsync -t server:say-so/deploy/backups/*.tar.age .
```

`docker compose ps` shows `backup` as unhealthy when there was none for 26 hours.

**To restore** into an empty setup, do steps 1 to 4 above, with the same `GLITCHTIP_KEY` but still without the
lines for [GitHub](#github). Then, from the computer with the key:

```sh
age -d -i say-so.key 2026-12-29.tar.age | ssh server 'cd say-so/deploy && docker compose run --rm -T backup restore'
```

After that `docker compose up -d`. The users of GlitchTip are in the backup too. Two things from after it are not:

- **Releases:** announce them again, each with the time it was announced first, such as `"announced":"2026-12-28T10:30:00Z"` next to the
  features. With the time of now, issues that were closed since then would open again for them.
- **Deleted reports:** run `forget.sh` again for each.

Only then add the lines for GitHub and run `docker compose up -d` again. Before that, a report that was deleted since the backup could get a
public issue, which stays.

The issues are read again, and those from after the backup are known by their hidden line. Where someone took it out, another issue is opened. Where
someone copied it into a second issue, the dashboard finds the report by neither number, and neither is updated any more. If two were exchanged,
it shows the wrong one. For a report that came after the backup, it has nothing to show. Issues in a repository that an
app used before aren't read again, so the dashboard doesn't know them any more.

## When someone wants their report deleted

`./forget.sh 5f0c...` with the number that the app showed. It deletes the report here and in GlitchTip, and one that only arrives
later isn't kept. If GlitchTip was slow, the next nightly backup deletes its copy. The backups made before still have it until
they are deleted, so tell the person [how long that takes](#backups).

It needs those 32 digits, which the app showed to the sender alone. An issue's number is there for everyone to read, so it proves
nothing. An issue about a deleted report can stay, as it never had the text. The dashboard then says for its number that the report is gone.

## Addresses of senders

They are never stored. `caddy.json` keeps no access log and leaves out the log of failed requests, which would name them.
