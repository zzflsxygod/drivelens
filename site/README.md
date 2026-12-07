# DriveLens website

The landing page for DriveLens, in Chinese, English and Japanese (one page; the language menu switches
it, and `?lang=zh|en|ja` picks one). Published at https://drivelens-site.oharuru.com
(Cloudflare Pages project `drivelens-site`).

## Files

- `index.html`: the whole page (HTML, CSS and the i18n script). All visitor-facing text lives in the
  `T = { zh, en, ja }` dictionary near the end; elements carry `data-t="key"`.
- `build.mjs`: builds `site/dist/`. It fills in `{{VERSION}}` from `app/package.json` and copies
  `docs/screenshots/*` to `dist/shots/`, so the page always shows the screenshots in the repo.
  No dependencies.

## Build and preview

```bash
node site/build.mjs
npx --yes serve site/dist        # or any static file server
```

## Deploy

`.github/workflows/site.yml` deploys automatically when a release tag `vX.Y.Z` is pushed (the same tag as
the web app release). A manual run (Actions → Website → Run workflow, `deploy` ticked) deploys the
current branch. Pull requests that touch the site only build it.

The workflow uses the repository secrets `CLOUDFLARE_API_TOKEN` (Account → Cloudflare Pages → Edit) and
`CLOUDFLARE_ACCOUNT_ID`, the same ones `web.yml` uses. Set the repository variable `CF_SITE_PROJECT` to use
another Pages project name. It never deploys to the web app's project.

## Each release

The version number in the hero updates by itself. The "New in vX.Y.Z" section (nav label `nav3`, tag
`ntag`, and the `n…` keys) is written by hand: update it in all three languages when a release adds
features worth showing. The day timeline and frequent places panels are drawn mock-ups with demo data.
