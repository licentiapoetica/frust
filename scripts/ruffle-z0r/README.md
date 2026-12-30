# einsz's Ruffle

[einsz/ruffle](https://github.com/einsz/ruffle), branch `z0r`, is Ruffle with fixes that aren't
upstream yet. It publishes no builds, so we build its web player and attach it to a release of this
repository. `build.json` pins the commit, the file and its checksum; `npm run vendor` (and the Docker
build) installs it into `public/s/ruffle-z0r/`.

Taking a newer version:

```bash
COMMIT=$(git ls-remote https://github.com/einsz/ruffle.git refs/heads/z0r | cut -f1)
docker build --build-arg COMMIT=$COMMIT --output tmp/ruffle-z0r scripts/ruffle-z0r
tar --owner=0 --group=0 --mode=u=rwX,go=rX -czf tmp/ruffle-z0r.tar.gz -C tmp/ruffle-z0r .
sha256sum tmp/ruffle-z0r.tar.gz
gh release create ruffle-z0r-${COMMIT:0:9} tmp/ruffle-z0r.tar.gz --latest=false \
  --title "einsz/ruffle ${COMMIT:0:9}" --notes "Web player built from https://github.com/einsz/ruffle/commit/$COMMIT"
```

Then put the commit, the release's address and the checksum into `build.json`, run `npm run vendor`,
play a few Flash files with the setting on einsz's build, and open a pull request.
