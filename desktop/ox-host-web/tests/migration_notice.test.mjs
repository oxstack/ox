// Keeps the PWA migration notice mounted, exact, and free of invented release links.
import { readFileSync } from "node:fs";
import { test } from "node:test";
import assert from "node:assert/strict";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const html = read("../assets/index.html");
const app = read("../assets/app.js");
const settings = read("../assets/settings.js");
const readme = read("../../../README.md");
const { TESTFLIGHT_INVITATION } = await import("../assets/settings.js");

test("the migration notice is mounted for unpaired and paired sessions", () => {
  for (const id of ["pair-migration", "migration-notice"]) {
    assert.equal(
      (html.match(new RegExp(`id="${id}"`, "g")) || []).length,
      1,
      `${id} is mounted once`,
    );
    assert.match(
      html,
      new RegExp(`id="${id}"[^>]*class="migration-notice"`),
    );
  }
  assert.match(app, /showMigrationNotice\("pair-migration"\)/);
  assert.match(app, /showMigrationNotice\("migration-notice"\)/);
  assert.match(settings, /body\.append\(migrationCard\(\)\)/);
});

test("the migration notice names the native app and the pairing path", () => {
  assert.match(settings, /OX is moving to the native mobile app/);
  assert.match(settings, /continues to work during the transition/);
  assert.match(settings, /ox host pair/);
  assert.match(
    settings,
    /ask the OX operator for a Google Play internal-testing invitation/,
  );
});

test("the iPhone invitation is the exact committed TestFlight link", () => {
  assert.equal(
    TESTFLIGHT_INVITATION,
    "https://testflight.apple.com/join/rFUxRdY8",
  );
  assert.ok(readme.includes(TESTFLIGHT_INVITATION));
});

test("Android points to the operator instead of a fabricated public link", () => {
  assert.doesNotMatch(settings, /play\.google\.com/);
  assert.doesNotMatch(
    settings,
    /Android[^.]*(available now|download now|released|public beta)/i,
  );
});
