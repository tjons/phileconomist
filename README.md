# phillydata

A static site of regional economic data for the Philadelphia-Camden-Wilmington
metropolitan area, built by a Rust program from public sources and served from
an nginx container.

Inspired by [Pittsburgh Regional Economic Data](https://www.briem.com/econdata.html)
by Christopher Briem. This project borrows that page's idea of a single page
that keeps a region's key numbers current. The design, text and code are
separate work, and the credit is shown on the generated site as well: a test
and the deploy smoke test both fail if it goes missing.

## What is on the page

Eight sections, six headline tiles, and a download for every figure:

| Section | What it shows |
|---|---|
| Unemployment | The metro rate against the national rate, and the gap between them |
| Jobs | Payroll jobs against the nation, the labor force, and jobs by county of work |
| Industries | Change over the year and share of jobs by industry; manufacturing since 1990; hospitals, universities, pharmaceuticals and research |
| Output | GDP for the area and by county |
| People | Population, why it changed, and a county table |
| Housing | House prices against the nation, and homes authorized by permits |
| Workforce | Jobs by the worker's age, education, race and sex |
| City and region | Philadelphia Fed surveys and state indexes; city permits, licences, property sales and tax collections; SEPTA ridership; airport traffic |

Every chart has its figures as a table underneath and as a CSV file. The About
section links two files that carry everything: an Excel workbook with a sheet
per figure, and one long CSV of every series collected.

## Sources

| Id | What | Publisher | How it is fetched |
|---|---|---|---|
| `bls` | Unemployment, labor force and payroll jobs, metro and U.S. | U.S. Bureau of Labor Statistics | Public Data API v1, no key: one query on most days, four about once a month |
| `fedmsa` | Seasonally adjusted metro unemployment and resident employment | Federal Reserve Bank of Philadelphia | One `.xls` workbook |
| `qwi` | Jobs by county and by worker age, sex, education and race | U.S. Census Bureau | Twelve gzip files, about 900 MB, streamed and filtered; fetched again only when the release changes |
| `qcew` | Jobs, establishments and wages in five industries, by county | U.S. Bureau of Labor Statistics | One CSV per industry per year, 2014 on; only the last two years on a routine run |
| `bea` | GDP by county | U.S. Bureau of Economic Analysis | One zip archive |
| `popest` | Population and components of change by county | U.S. Census Bureau | One CSV; a newer vintage is looked for on each run |
| `fhfa` | Purchase-only house price index, metro and U.S. | Federal Housing Finance Agency | One workbook and one text file |
| `bps` | Housing units authorized by permits, by county | U.S. Census Bureau | One file per year, 1990 on; only the last two years on a routine run |
| `mbos` | Manufacturing Business Outlook Survey | Federal Reserve Bank of Philadelphia | One CSV file |
| `nbos` | Nonmanufacturing Business Outlook Survey | Federal Reserve Bank of Philadelphia | One workbook |
| `coincident` | Coincident indexes for Pennsylvania, New Jersey, Delaware and the U.S. | Federal Reserve Bank of Philadelphia | One `.xls` workbook |
| `phlopen` | Building permits and commercial activity licences | City of Philadelphia | Four queries to the city's open-data SQL service |
| `rtt` | Property sales and median price | City of Philadelphia | One 1.9 GB CSV, streamed and reduced to monthly counts; fetched again only when the file changes |
| `septa` | Average daily ridership by mode | SEPTA | One query to its open-data service |
| `airport` | Passengers, cargo and aircraft movements | Philadelphia International Airport | Monthly PDF reports found on an index page; only new or replaced reports are fetched |
| `cityrev` | City tax collections | City of Philadelphia, Department of Revenue | Monthly PDF statements found on one index page per fiscal year; only new or replaced statements are fetched |

No source needs an API key. A first run downloads about 3 GB and takes around
fifteen minutes; a routine run makes a few dozen small requests.

Things worth knowing before changing a source:

- The keyless BLS API allows 25 queries a day from one address. The run
  ledger counts them and stops at 20, so repeated manual runs cannot lock out
  the scheduled one. The BLS terms of service require the notice that appears
  in the page's sources table.
- The Census file server answers a request for a file that does not exist
  with status 200 and an HTML error page. A download from it counts only if
  it starts like the file it should be.
- BLS withholds a county's jobs and wages in an industry where one or two
  employers dominate. The industry table counts the counties that are
  published and says how many; it does not estimate the rest.
- The seasonally adjusted metro unemployment rate comes from a Philadelphia
  Fed workbook that is not an advertised product. If it falls more than two
  months behind BLS, the page switches to the unadjusted BLS rate, says so,
  and drops the comparison with the national rate.
- The two PDF sources are read with `pdftotext -layout` (poppler-utils, which
  the generator image installs). A report is accepted only if its own
  arithmetic holds: domestic plus international passengers equal the total,
  and a tax's change over the year equals this year's figure minus last
  year's. A report that fails is skipped and its month is left as a gap, or,
  for tax collections, worked out from the statements either side and marked
  as estimated.
- The airport's index page links July 2020 to the July 2021 report. The
  month printed inside a report decides what it is, so that month stays empty
  rather than being filled with another year's figures.
- A property sale is counted in the month its deed is dated, not the month
  it was recorded. The Department of Records fell months behind in 2021 and
  caught up in early 2022, so counts by recording date show a slump and a
  boom that did not happen. Deeds take weeks to be recorded, so the last
  month the file reaches is dropped, the two before it are marked
  preliminary, and running totals on the page stop before those.
- The city's June revenue statement closes the fiscal year and has four
  extra columns for accruals. The figures kept are collections as received,
  before accruals, which is what every other month's statement gives and
  what the next year's statements repeat as last year's total.
- A month with no airport report of its own is worked out from the
  year-to-date totals in the reports either side of it and marked as
  estimated. For July 2020 the result is within 0.1% of what the July 2021
  report later printed for the year before.
- After fixing a parser, `phillydata fetch <source> --full` fetches that
  source's whole history again. The stored data is replaced only if the new
  data passes its checks, one of which is that history has not shrunk. When
  the fix is meant to remove something, use `--replace` instead of `--full`.

## How it works

`phillydata` is a generator. It downloads each source's files, checks them,
keeps the last good copy of each, and writes a complete static site. It does
not serve anything.

```
sources ──fetch──> raw files ──parse──> series ──validate──> last good data ──build──> out/public
```

- A source's data is replaced only when the new download parses and passes
  its checks. Otherwise the previous data stays, the sources table marks
  that source as delayed, and so does each figure drawn from it.
- Each source says how often it is worth checking (daily, weekly or
  monthly) and fetches only what is new, so the program can be run as often
  as you like.
- Text, tables and summaries are rendered into the HTML. The browser's only
  job is drawing charts from small JSON files, with a vendored copy of
  Chart.js. The page makes no requests to any other site.
- No API keys are used.

## Run it locally

Needs Rust 1.89 or newer.

```sh
cargo test                                         # offline; never touches the network
cargo run -- run --data-dir var --out out/public   # fetch what is due, then build
cargo run -- status --data-dir var                 # when each source was last checked
python3 -m http.server -d out/public 8000          # preview at http://localhost:8000
```

Other subcommands: `fetch <source>` refreshes one source, `build` rebuilds the
site from stored data without fetching, and `parse <source> <file>` runs one
parser on a saved document and prints the series, which is how a parser is
debugged against a file that broke it.

`run` exits 0 when everything is current, 2 when the site was built but some
source is delayed, and 1 when nothing was built. A command line it cannot
understand exits 64, so that a mistyped option is never mistaken for a
delayed source.

To look at the result without opening a browser, `tools/screenshot.mjs` drives
headless Firefox, waits for the charts, and reports anything the page logged.
It needs Node 22 and Firefox; its header lists the options (phone width,
hover, keyboard, scripts off).

## Run it in containers

Needs Docker or Podman, and nothing else on the host.

```sh
deploy/refresh.sh            # ENGINE=podman deploy/refresh.sh for Podman
```

The script builds the generator image if it is missing, runs it, and, if the
output changed, bakes `out/public` into a new `phillydata-site` image, smoke
tests that image, and swaps the running container for it. The site is then on
http://127.0.0.1:8080 (change with `LISTEN`). The last ten site images are
kept; to roll back, start an older tag.

After changing the code, run `deploy/refresh.sh --rebuild-generator`.

## Put it on a server

The server needs a container engine and a checkout of this repository. No
Rust toolchain is needed there: the generator is built inside its own image.

1. Check the repository out, for example to `/opt/philly-data`, as the
   account that will run it. That account must be able to run the container
   engine.
2. Run `deploy/refresh.sh` once by hand. The first run builds the generator
   image, downloads everything, and starts the site on `127.0.0.1:8080`.
3. Point your reverse proxy at that address. The container speaks plain
   HTTP; TLS and the public hostname belong to the proxy.
4. Edit `User`, `WorkingDirectory` and `ExecStart` in
   `deploy/phillydata-refresh.service` to match, then install the timer:

   ```sh
   sudo cp deploy/phillydata-refresh.service deploy/phillydata-refresh.timer /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl enable --now phillydata-refresh.timer
   ```

The timer runs the refresh twice a day. What to watch afterwards:

- `/status.json` on the site lists, for each source, how far its data runs,
  when it was last checked, and whether it is current.
- `journalctl -u phillydata-refresh` has each run's log. The unit treats
  exit status 2 (published, but a source is behind) as success; set
  `OnFailure=` in the service file to be told about outright failures.
- The state in `var/` is small (tens of megabytes) and can be deleted to
  start over, at the cost of one full download.

### Updating a running server

The timer only refreshes the data. It does not pull new code, and it builds
the generator image only when that image is missing, so after a change to the
code, the page template or the stylesheet the server keeps publishing with
the old generator until you rebuild it. On the server, in the checkout:

```sh
git pull
deploy/refresh.sh --rebuild-generator
```

This rebuilds the generator from the new code, regenerates the site, and
swaps the container as usual; the timer's later runs use the new image. If a
scheduled run is in progress, the generator refuses to start rather than
wait; run the command again once it has finished.

## Layout

| Path | What it is |
|---|---|
| `src/sources/` | One module per data source: where to fetch, how to parse |
| `src/model.rs` | Series, observations, periods, and the statuses a value can have |
| `src/store.rs` | The data directory: raw downloads, last good data, run ledger |
| `src/validate.rs` | Checks new data must pass before it replaces the old |
| `src/site/` | The site builder: sections, charts, formatting |
| `templates/`, `assets/` | The page template, stylesheet, chart script, vendored Chart.js |
| `Containerfile.gen`, `Containerfile` | The generator image and the nginx site image |
| `src/pdftext.rs` | Turns a PDF into text by calling `pdftotext` |
| `src/derive.rs` | Sums, indexes, running totals and other figures calculated from the published ones |
| `deploy/` | nginx configuration, the refresh script, and the systemd service and timer |
| `tests/fixtures/` | Saved source documents the parsers are tested against |
| `tools/screenshot.mjs` | Screenshots the page in headless Firefox once its charts have drawn |

## Third-party code

`assets/vendor/chart.umd.min.js` is Chart.js 4.6.3 (MIT), taken from the npm
package after checking the tarball against the registry's integrity hash.
See `assets/vendor/README.md`.
