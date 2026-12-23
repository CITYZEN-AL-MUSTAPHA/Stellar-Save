// Library package: shared rules only, no runtime-specific globals.
import base, { nodeGlobals } from '../../eslint.config.base.js';

/** @type {import('typescript-eslint').ConfigArray} */
export default [
  ...base,
  {
    // Build/CLI scripts under scripts/ run in Node and may use process, __dirname, etc.
    files: ['scripts/**/*.{js,mjs,cjs}'],
    languageOptions: {
      globals: nodeGlobals,
    },
  },
];
