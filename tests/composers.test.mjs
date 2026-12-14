// The composer matrix's committed bundle was built from the versions its lock file pins: each
// package tests/ui/composers/LICENSES.txt lists, which build.sh writes beside composers.bundle.js,
// has the version package-lock.json installs. A version bump without a rebuild fails here.
// Run with: node --test tests/composers.test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const folder = join(dirname(fileURLToPath(import.meta.url)), "ui", "composers");
// Windows checkouts may have CRLF line endings.
const read = (path) => readFileSync(join(folder, path), "utf8").replaceAll("\r\n", "\n");

test("every package in the composer bundle has the version its lock file pins", () => {
  const listed = [...read("LICENSES.txt").matchAll(/^((?:@[^/\s]+\/)?[^@\s]+) (\S+) \([^)]*\)$/gm)];
  assert.ok(listed.length > 0, "LICENSES.txt lists the bundled packages as `name version (licence)`");
  const { packages } = JSON.parse(read("package-lock.json"));
  for (const [, name, version] of listed) {
    // A package can be installed at the top level or nested under the package that needs it.
    const locked = Object.entries(packages)
      .filter(([path]) => path === `node_modules/${name}` || path.endsWith(`/node_modules/${name}`))
      .map(([, entry]) => entry.version);
    assert.ok(locked.length > 0, `${name} is in LICENSES.txt but not in package-lock.json. Run tests/ui/composers/build.sh.`);
    assert.ok(locked.includes(version), `LICENSES.txt has ${name} ${version}, but package-lock.json pins ${locked.join(", ")}. Run tests/ui/composers/build.sh and commit composers.bundle.js and LICENSES.txt.`);
  }
});
