# Proving ground: simulated traffic

Scripted visitors for the v1.0 proving ground (main spec, "Simulated
traffic"; DECISIONS.md, "v1.0 proving ground"). One command takes a file of
sites, spreads the visitors over containers (and machines), plays a run shape
and writes a JSON result and a summary table. The test host itself (LXD, names,
certificates, payment sandbox) is not set up here.

```sh
cd bench/proving-ground
cp targets.example.json targets.json      # then edit; it is not in git
python3 run.py --targets targets.json --shape ramp
```

It needs Docker and Python 3.9 or later, nothing else. `smoke.sh` runs all
four shapes in about five minutes against a local copy of `examples/cms-site`.

## Visitors

| Scenario | What it does | Needs in the targets file |
| --- | --- | --- |
| `readers` | 3 to 8 pages by following links, with the stylesheets, scripts and pictures a browser would fetch once; a search now and then | `paths`, optional `search` |
| `members` | sign up, read the 6-digit code from Mailpit, sign in, use signed-in pages, sign out, come back | `members`, `mailpit`; the site's `[auth] registration = "open"` |
| `senders` | open a form, take longer than the spam guard's minimum, send it, see the answer | `form` |
| `live` | open a page and follow its `/_engine/live` event stream | `live` |
| `editors` | sign in by emailed code, edit published items with "Save and publish", wait until the public page shows the edit | `editors`, `mailpit` |

Visitors are shared 70/10/10/10 over the first four (those a site has);
`weight` sets a site's share, `mix` a site's own proportions. There is one
editor per account listed, whatever the number of visitors. Every person has
their own connections, cookies and cache, and reads each page for
`--think 1-5` seconds.

**Editors** work with a normal sign-in: the engine lets an editor without a
passkey use an emailed code (D009). Make the accounts first, without
a passkey: `engine user create --site S --email E --name N --role editor`.
Administrators always need a passkey and are not simulated. A site whose admin
is on its own origin behind the door is not supported: the script has no door
link. Nothing in a site is loosened for the test.

**Members and bookings** has a slot: the `bookings` entry in
`targets.example.json`, switched off. Once that site exists, its sign-up and
live visitors work from the entry; booking, cancelling and paying need a new
function in `generator/scenarios.mjs`. Until then a site with a `bookings` part
gets a note in its results that nobody books.

## Run shapes

| `--shape` | What happens | Options |
| --- | --- | --- |
| `ramp` | steps of 60 s, half as many visitors again each time, until p95 passes 3 times the first step's (and 100 ms) or errors pass 1% | `--visitors --step --ramp-factor --max-visitors --p95-factor --p95-floor --error-rate` |
| `spike` | a base, then 5 times as many at once, then the base again | `--visitors --spike-factor --step` |
| `soak` | a steady number for 24 hours | `--visitors --duration` |
| `wake` | no visitors for `--idle`, then one look: the published page, the first page that needs what sleeps, the same page awake | `--idle --cycles` |

The first 20% of a ramp step (10% of a soak, at most a minute) is settling
time and is not counted; a spike counts from its first second. For `wake`, the site must be
set to sleep by its host (`db_sleep_seconds`, start on demand), and `--idle`
must be longer than that. The result cannot tell whether a site really slept:
compare `first` with `warm`, and check the engine's log.

**Known today:** a database only goes to sleep with `db_sleep_seconds` below 5.
The control room counts the jobs every 5 seconds
(`crates/engine-cli/src/control/mod.rs`, `read_jobs`) without marking that as
background work, so a longer quiet time never runs out. Wake figures with a
realistic sleep time need that fixed in the engine first.

## Several containers and machines

`--containers 4` splits this machine's share over four processes; one
container uses at most about one core. For two machines, give both the same
options and targets, and each its share and the same start (UTC):

```sh
python3 run.py --targets targets.json --shape soak --visitors 400 --machine 1/2 --start-at 14:30
python  run.py --targets targets.json --shape soak --visitors 400 --machine 2/2 --start-at 14:30   # Windows
python3 merge.py results/*-m1.json other/*-m2.json --host host.json --out merged.json
```

`--visitors` is the total over all machines. In a ramp each machine stops by
its own figures; the merge uses the steps both played and works out the rise
again from the combined figures.

Windows needs Docker Desktop (Linux containers) and Python; the code has no
Linux-only step there except the host figures. **This has not been run on
Windows yet.** Names come from the machine's own hosts file: `run.py` looks
them up and hands the containers the address, so containers need no hosts
entries. A loopback target is dialled as `host.docker.internal` there.

`ca` in the targets file is an extra certificate authority (PEM, relative to
that file), such as the front door's local root. It is added to the usual ones;
certificates are always checked.

**Only your own sites:** a target must be loopback, a private address or a
`.test` name. Anything else is refused unless `--allow-public-targets` is
given. Visitors never follow a link or redirect to another origin.

## Limits per network

The engine limits some things per client address. All visitors of one machine
share an address, so a few hundred of them look like one very busy network:

| Limit | Engine's default | Over it |
| --- | --- | --- |
| Emailed sign-ins | 10 in 15 minutes (3 per account), fixed | **no mail and no 429**: the page answers as usual, and the network is on hold for 15 minutes |
| Sign-ups | 5 an hour, `[auth] max_registrations_per_address` | 429, and a hold |
| Form posts | 10 an hour per form, `[spam] max_per_hour` | 429 |
| Requests | `rate limit per address` in the control room, off by default | 429 |

These limits are part of what is being tested and are not changed for it.
Instead:

- **429 is counted apart** (`limited_429`), never as an error, and is left out
  of the latencies and the error rate. A refusal is the engine working, and it
  is quick, so counting it would make a limited site look fast.
- **Visitors are paced by default.** Each machine spends at most 9 sign-ins,
  5 sign-ups and 10 form posts per window and site, split over its
  containers and remembered between runs (`.used.json` beside the results). Part of the
  sign-ins is kept for the editors. Others wait;
  a note in the result says how many. So sign-up, sign-in and form figures
  come from few samples per machine, and more machines give more of them.
- A site with its own settings says so in `limits`, as `[times, seconds]`.
  `--sign-ins` gives one run its own small budget.
- `--unpaced` drops the pacing, to see the limits at work. An emailed code
  that never came is then counted as `no_mail`.

Two machines behind one address translation share a limit: lower `limits`.

## Results

`results/<run>-<shape>-m<machine>.json` (not in git: it names your hosts).
Per phase and scenario: `requests`, `per_second`, `p50_ms`, `p95_ms`,
`p99_ms`, `errors`, `error_rate`, `limited_429`, `causes` (what the errors
were), `counts` (sign-ins, sent forms, live events, edits) and `times_ms`
(`mail`: until the code arrived; `publish`: until the edit was public). Then a
`timeline`, the run's total `counts` (settling time included, which the
phases leave out), the ramp's `knee`, `wakes`, `hosts` and `notes`. A run that was cut
short has `"complete": false`, and `run.py` exits with 1.

Latency is from sending a request to the last byte of its answer; for `live`,
to the open stream. An error is no answer, an unexpected status or a page
without what the script needs.

**Host figures** (CPU, memory, disk, energy) are of the machine `run.py` runs
on: `target` when the sites are on loopback, otherwise `generator`, which
tells whether the generator was the bottleneck. For sites on another host,
run `python3 hoststats.py --out host.json` there during the run and give the
file to `merge.py --host`; the two clocks must agree. Energy comes from RAPL
and covers the whole processor, all sites together. Where the host does not
expose it, or only to root, the result says `absent` and why. Database figures
are not collected.

## Design choices

- **A small generator on Node's standard library, not k6.** k6 was the
  suggestion. Its trend metric keeps every sample in memory
  (`metrics/sink.go`, December 2026), which a 24-hour soak cannot afford; its
  summary has percentiles, which cannot be added up over machines; and the
  stock image has no event-stream client, so live pages would need a custom
  build. The generator has no packages to install, and its image is
  pinned by digest. It is a test tool: nothing of it is linked or shipped.
- **Histograms with 2% buckets**, so percentiles are within 1% at constant
  memory, and merging adds counts.
- **The shape is in `run.py`, the visitors are in the containers.** Containers
  take orders on standard input and report on standard output: no ports and no
  shared files. They stop when that input closes, so a killed
  `run.py` leaves no load behind.
- **`bench/merge.py` and `bench/report.py` were not reused:** one replaces
  figures in the published comparison's `results.json`, the other prints that
  file's fixed sections.
- **HTTP/1.1 only**, over TLS where the target has it. HTTP/2 and HTTP/3 of
  the front door are not exercised.

Tests: `node --test bench/proving-ground/tests/*.mjs` and
`python3 -m unittest discover -s bench/proving-ground/tests`.
