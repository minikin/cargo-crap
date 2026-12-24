import { test } from "node:test";
import assert from "node:assert/strict";
import { discountPercent } from "./discount.ts";

test("a small order gets no discount", () => {
  assert.equal(discountPercent(50, false), 0);
});
