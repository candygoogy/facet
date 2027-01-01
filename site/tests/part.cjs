const {test} = require('node:test');

const browser = process.env.FACET_TEST_BROWSER || '';
const part = process.env.FACET_TEST_PART;
if (browser && !['chromium','firefox','webkit'].includes(browser)) {
  throw new Error('Invalid FACET_TEST_BROWSER "' + browser + '": expected chromium, firefox, or webkit');
}
const parts = browser === 'firefox' ? ['1/1'] : ['1/2','2/2'];
if (part !== undefined && (!browser || !parts.includes(part))) {
  throw new Error('Invalid FACET_TEST_PART "' + part + '" for browser "' + browser + '"');
}

exports.wantBrowser = name => !browser || browser === name;
exports.wantUnit = exports.wantBrowser('chromium');

// Each file registers tests in the same order on both runners. Alternate
// between them after filtering by browser, including the unit tests.
exports.registerTests = (options = {}) => {
  let index = 0;
  return (name, body) => {
    if (!part || parts[index++ % parts.length] === part) test(name, options, body);
  };
};
