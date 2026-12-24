import { test } from "node:test";
import assert from "node:assert/strict";
import { discountPercent } from "./discount.ts";

test("the module loads", () => {
  assert.equal(typeof discountPercent, "function");
});
