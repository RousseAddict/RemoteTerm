// Checks that the page still runs on iOS 12.2+ (Safari 12.1), the iPhone 5s app's WebKit.
// One syntax error there and the page stays blank, with no message, so run this after editing
// anything under web/ (ios/build.sh runs it before every build).
//
//   ACORN=/path/to/acorn/dist/acorn.js node web/safari12-check.mjs
//
// acorn is any acorn 8.x already on the machine (pure JS, no dependencies); nothing is installed.
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

if (!process.env.ACORN) {
  console.error('set ACORN to acorn/dist/acorn.js');
  process.exit(2);
}
const acorn = createRequire(import.meta.url)(process.env.ACORN);
const web = dirname(fileURLToPath(import.meta.url));
const read = (f) => readFileSync(join(web, f), 'utf8');
const problems = [];

// Old WebKit makes every element id/name of the page a non-configurable property of `window`, so
// a top-level `const direct` next to <textarea id="direct"> is a SyntaxError there ("Can't create
// duplicate variable that shadows a global property") and the whole script never runs.
const ids = new Set([...read('index.html').matchAll(/\s(?:id|name)="([^"]+)"/g)].map((m) => m[1]));

// Safari 12.1 parses all of ES2019 except regex lookbehind (Safari 16.4).
const served = ['compat.js', 'vendor/safari12/xterm.js', 'vendor/safari12/addon-fit.js', 'app.js', 'agent.js'];
for (const f of served) {
  try {
    const ast = acorn.parse(read(f), {
      ecmaVersion: 2019,
      sourceType: 'script',
      locations: true,
      onToken: (t) => {
        if (t.type.label === 'regexp' && /\(\?<[=!]/.test(t.value.pattern)) problems.push(`${f}: regex lookbehind ${t.value.pattern}`);
      },
    });
    for (const n of ast.body) {
      const names = n.type === 'VariableDeclaration' && n.kind !== 'var' ? n.declarations.map((d) => d.id.name)
        : n.type === 'FunctionDeclaration' || n.type === 'ClassDeclaration' ? [n.id.name] : [];
      for (const name of names) {
        if (ids.has(name)) problems.push(`${f}:${n.loc.start.line}: top-level '${name}' has the name of an element id: rename it`);
      }
    }
  } catch (e) {
    problems.push(`${f}: ${e.message} (newer than Safari 12 syntax)`);
  }
}

// APIs newer than Safari 12.1 that compat.js doesn't polyfill, in the page's own code.
const apis = [
  [/\.replaceAll\(/, 'String.replaceAll (Safari 13.1)'],
  [/\.at\(-?\d/, 'Array/String.at (Safari 15.4)'],
  [/structuredClone\(/, 'structuredClone (Safari 15.4)'],
  [/Object\.hasOwn\(/, 'Object.hasOwn (Safari 15.4)'],
  [/\.findLast(Index)?\(/, 'Array.findLast (Safari 15.4)'],
  [/navigator\.clipboard/, 'navigator.clipboard (Safari 13.1)'],
  [/new ResizeObserver/, 'ResizeObserver (Safari 13.1)'],
  [/addEventListener\('pointer/, "pointer events (iOS 13): use onPress() / the 'pointerEvents' switch"],
];
for (const f of ['app.js', 'agent.js']) {
  const lines = read(f).split('\n');
  lines.forEach((line, i) => {
    for (const [re, what] of apis) {
      if (!re.test(line)) continue;
      if (what.startsWith('pointer') && /pointerEvents/.test(line + lines[i - 1])) continue; // behind the switch
      problems.push(`${f}:${i + 1}: ${what}`);
    }
  });
}

// CSS Safari 12 drops: `inset` (14.1), unprefixed sticky (13). Flex `gap` is rebuilt by compat.js.
read('app.css').split('\n').forEach((line, i) => {
  if (/(^|[\s;{])inset\s*:/.test(line)) problems.push(`app.css:${i + 1}: inset (Safari 14.1): use top/right/bottom/left`);
  if (/position:\s*sticky/.test(line) && !/-webkit-sticky/.test(line)) problems.push(`app.css:${i + 1}: add position: -webkit-sticky first`);
});

if (problems.length) {
  console.error(`Not iOS 12-safe:\n  ${problems.join('\n  ')}`);
  process.exit(1);
}
console.log(`iOS 12 check: OK (${served.length} scripts parse as ES2019, no newer APIs, CSS fine)`);
