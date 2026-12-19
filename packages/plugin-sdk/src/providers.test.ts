import assert from "node:assert/strict";
import test from "node:test";
import { ProviderRegistry, providerCatalog } from "./providers.js";

test("a stale provider lease cannot remove a reloaded provider, even for the same implementation", () => {
  const registry = new ProviderRegistry<{display: () => number; controller: () => string}>();
  const display = () => 60;
  const first = registry.register("display", display);
  assert.throws(() => registry.register("display", display), /already registered/);
  registry.clear();
  registry.register("display", display);
  first.dispose();
  assert.throws(() => registry.select("display", "controller"), /unavailable/);
  registry.register("controller", () => "connected");
  const both = registry.select("display", "controller");
  assert.equal(both.display(), 60);
  assert.equal(both.controller(), "connected");
  assert.deepEqual(Object.keys(registry.select("controller")), ["controller"]);
  assert.ok(Object.isFrozen(both));
});

test("catalog does not inherit object properties as provider ids", () => {
  const catalog = providerCatalog({ ["__proto__"]: 7 });
  assert.equal(Object.getPrototypeOf(catalog), null);
  assert.equal(catalog["__proto__"], 7);
  assert.equal(Object.hasOwn(catalog, "constructor"), false);
});
