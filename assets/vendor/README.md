# Vendored files

Files here are copied from upstream unmodified and compiled into the binary.

| File | Upstream | Version | Licence |
|---|---|---|---|
| `chart.umd.min.js` | `dist/chart.umd.min.js` from the npm package `chart.js` | 4.6.3 | MIT (`chartjs-LICENSE.md`) |

## How `chart.umd.min.js` was obtained

1. Downloaded `https://registry.npmjs.org/chart.js/-/chart.js-4.6.3.tgz`.
2. Checked the tarball's SHA-512 against the `dist.integrity` value the npm
   registry publishes for that version:
   `sha512-KbF9XJ3USE/eqhh5yNJh5fNIu/yDtVabYaNk2SueG86wpmN4XPAp+EAiOsTMQWdvnhUEDfvqd3RJuM37cWEKXg==`
3. Extracted `package/dist/chart.umd.min.js` and `package/LICENSE.md`.

SHA-256 of the extracted `chart.umd.min.js`:
`aa7281a46b2bee72d57d87f710ff7d4e085b6c44681b0eb79556dd2513c96ea8`

To update, repeat the steps for the new version and change this table.
