const assert = require("node:assert");
const { one } = require("./index.js");
assert.strictEqual(one(), 1);
// Red when the run sets FIXTURE_RED=1.
assert.ok(!process.env.FIXTURE_RED);
