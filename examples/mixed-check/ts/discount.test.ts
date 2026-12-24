import { test } from "node:test";
import assert from "node:assert/strict";
import { discountPercent } from "./discount.ts";

test("members and large orders get a discount", () => {
  assert.equal(discountPercent(50, false), 0);
  assert.equal(discountPercent(200, true), 15);
});
