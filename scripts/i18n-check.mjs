#!/usr/bin/env node
// Checks the translation files against each other and against the code.
//
//   node scripts/i18n-check.mjs            every language has every English key, with the
//                                          same {params} and tags; every t('key') in src/
//                                          exists in English
//   node scripts/i18n-check.mjs --unused   also lists English keys no code names
//   node scripts/i18n-check.mjs --strings [path…]
//                                          lists text in .svelte/.ts files that looks like
//                                          English left in the code (a heuristic: review it)
//
// Exits 1 when it finds a problem (not for --unused or --strings, which only report).

import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';

const root = join(import.meta.dirname, '..');
const src = join(root, 'src');
const localesDir = join(src, 'locales');
const PLURAL = new Set(['zero', 'one', 'two', 'few', 'many', 'other']);
const args = process.argv.slice(2);

function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) {
      if (name !== 'locales') walk(p, out);
    } else if (/\.(svelte|ts)$/.test(name)) out.push(p);
  }
  return out;
}

function isPlural(v) {
  return v && typeof v === 'object' && typeof v.other === 'string' && Object.keys(v).every((k) => PLURAL.has(k));
}

/** key → string | plural object */
function flatten(obj, prefix, out) {
  for (const [k, v] of Object.entries(obj)) {
    const key = prefix ? `${prefix}.${k}` : k;
    if (typeof v === 'string' || isPlural(v)) out.set(key, v);
    else if (v && typeof v === 'object') flatten(v, key, out);
    else out.set(key, v);
  }
  return out;
}

function loadLocales() {
  const langs = {};
  for (const lang of readdirSync(localesDir)) {
    const dir = join(localesDir, lang);
    if (!statSync(dir).isDirectory()) continue;
    const map = new Map();
    for (const file of readdirSync(dir).filter((f) => f.endsWith('.json'))) {
      const ns = file.replace(/\.json$/, '');
      let data;
      try {
        data = JSON.parse(readFileSync(join(dir, file), 'utf8'));
      } catch (e) {
        console.error(`✗ ${lang}/${file}: not valid JSON (${e.message})`);
        process.exitCode = 1;
        continue;
      }
      flatten(data, ns, map);
    }
    langs[lang] = map;
  }
  return langs;
}

const forms = (v) => (typeof v === 'string' ? [v] : Object.values(v));
const params = (v) => new Set(forms(v).flatMap((s) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1])));
const tags = (v) => forms(v).flatMap((s) => [...s.matchAll(/<\/?(\w+)>/g)].map((m) => m[0])).sort().join(' ');
const same = (a, b) => a.size === b.size && [...a].every((x) => b.has(x));

function checkLocales(langs) {
  const en = langs.en;
  let problems = 0;
  for (const [key, v] of en) {
    if (typeof v !== 'string' && !isPlural(v)) {
      console.error(`✗ en: ${key} is neither text nor a plural`);
      problems++;
    }
  }
  for (const [lang, map] of Object.entries(langs)) {
    if (lang === 'en') continue;
    for (const [key, v] of en) {
      if (!map.has(key)) {
        console.error(`✗ ${lang}: missing ${key}`);
        problems++;
        continue;
      }
      const w = map.get(key);
      if (isPlural(v) !== isPlural(w)) {
        console.error(`✗ ${lang}: ${key} is ${isPlural(v) ? 'a plural' : 'text'} in English but not here`);
        problems++;
        continue;
      }
      const pe = params(v);
      const pw = params(w);
      // a plural form may leave {count} out ("one file")
      const pwc = new Set([...pw, ...(isPlural(w) && pe.has('count') ? ['count'] : [])]);
      if (!same(pe, pwc)) {
        console.error(`✗ ${lang}: ${key} has params {${[...pw].join(', ')}}, English has {${[...pe].join(', ')}}`);
        problems++;
      }
      if (typeof v === 'string' && tags(v) !== tags(w)) {
        console.error(`✗ ${lang}: ${key} has tags "${tags(w)}", English has "${tags(v)}"`);
        problems++;
      }
    }
    for (const key of map.keys()) {
      if (!en.has(key)) {
        console.error(`✗ ${lang}: ${key} is not in English`);
        problems++;
      }
    }
  }
  return problems;
}

/** Literal keys named in code: t('a.b'), tParts('a.b'), has('a.b'), k="a.b", and
 *  key prefixes of template keys: t(`a.b.${x}`) → "a.b." */
function keysInCode(files) {
  const literal = new Map();
  const prefixes = new Set();
  const re = /\b(?:t|tParts|has)\(\s*(['"`])([\w.-]+)(\$\{)?/g;
  const reTrans = /<Trans\s[^>]*\bk=(["'])([\w.-]+)\1/g;
  const reKeyish = /(['"`])((?:[a-z][\w]*\.){1,6}[\w]+)\1/g;
  const keyish = new Set();
  for (const f of files) {
    const text = readFileSync(f, 'utf8');
    for (const m of text.matchAll(re)) {
      if (m[1] === '`' && m[3]) prefixes.add(m[2]);
      else if (m[1] === '`' && /\$\{/.test(text.slice(m.index, m.index + 200).split('`')[1] ?? '')) prefixes.add(m[2]);
      else (literal.get(m[2]) ?? literal.set(m[2], []).get(m[2])).push(relative(root, f));
    }
    for (const m of text.matchAll(reTrans)) (literal.get(m[2]) ?? literal.set(m[2], []).get(m[2])).push(relative(root, f));
    for (const m of text.matchAll(reKeyish)) keyish.add(m[2]);
  }
  return { literal, prefixes, keyish };
}

function checkCode(langs) {
  const en = langs.en;
  const { literal, prefixes, keyish } = keysInCode(walk(src));
  let problems = 0;
  const isGroup = (k) => [...en.keys()].some((x) => x.startsWith(`${k}.`));
  for (const [key, where] of literal) {
    if (!en.has(key) && !isGroup(key)) {
      console.error(`✗ code: ${key} is not in English (${[...new Set(where)].join(', ')})`);
      problems++;
    }
  }
  if (args.includes('--unused')) {
    const unused = [...en.keys()].filter((k) => !literal.has(k) && !keyish.has(k) && ![...prefixes].some((p) => k.startsWith(p)));
    for (const k of unused) console.log(`? unused: ${k}`);
    console.log(`${unused.length} key(s) that no code names literally (some may be built at run time)`);
  }
  return problems;
}

// ------------------------------------------------------------------ --strings

/** Text in markup and string literals that reads like words for people. Files are
 *  parsed with Svelte's own parser (a .ts file as a <script lang="ts">), so markup text,
 *  literal attributes and string literals in code are told apart exactly. */
async function scanStrings(files) {
  const { parse } = await import('svelte/compiler');
  const skipAttr = /^(class|id|name|type|role|href|src|for|lang|style|value|autocomplete|inputmode|spellcheck|autocapitalize|d|viewBox|fill|stroke|xmlns|key|k|icon|size|tabindex|method|accept|pattern|data-[\w-]+|aria-(?!label|description|roledescription|placeholder)[\w-]+|preserveAspectRatio|vector-effect|stroke-linecap|stroke-linejoin|text-anchor|dominant-baseline|shape-rendering|width|height|rel|target|dir|draggable|enterkeyhint|transform|points|x\d?|y\d?|r|cx|cy|rx|ry|stroke-[\w-]+)$/;
  const keyCalls = new Set(['t', 'tParts', 'has', 'coreText', 'querySelector', 'querySelectorAll', 'getElementById', 'addEventListener', 'removeEventListener', 'matchMedia', 'setProperty', 'getPropertyValue', 'import', 'require', 'invoke', 'call', 'closest', 'matches', 'createElement', 'createElementNS', 'setAttribute', 'getAttribute', 'removeAttribute', 'toggle', 'contains', 'add', 'remove', 'getItem', 'setItem', 'removeItem', 'emit', 'listen', 'startsWith', 'endsWith', 'includes', 'split', 'join', 'replace', 'replaceAll', 'padStart', 'padEnd', 'Error']);
  const looksHuman = (s) => {
    const v = s.trim();
    if (!/[A-Za-z]{2,}/.test(v)) return false;
    if (/^[a-z][\w]*(\.[\w$-]+)+$/.test(v)) return false; // keys, dotted ids
    if (/^<[a-z]/.test(v)) return false; // SVG markup
    if (/^(?:translate[XY]?|rotate|scale|matrix)\(/.test(v)) return false; // CSS transforms
    if (/var\(--|color-mix\(|\d(px|em|rem|ms|s|%)\b|rgba?\(|!important/.test(v)) return false; // CSS values
    if (/^(?:#|--|\.|\/|\^|\\|https?:|data:|M\d|[a-z-]+\s*:\s|\$|@)/.test(v)) return false;
    if (/^(?:Ctrl|Alt|Shift|Meta|Cmd|Tab|Enter|Escape|Esc|Backspace|Delete|Del|Arrow\w+|Home|End|Page\w+|F\d+|Space|Insert)(?:[+ ]|$)/.test(v)) return false;
    if (/^[\w-]+$/.test(v)) return /^[A-Z][a-z]{2,}$/.test(v); // one word: only a Capitalized one
    if (/^[\w\s.:/,*()[\]-]+$/.test(v) && !/[A-Z]/.test(v) && !/\s[a-z]{3,}\s[a-z]{3,}/.test(v)) return false; // css classes, selectors, ids
    return /[A-Za-z]{3,}/.test(v) && (/\s/.test(v) || /[.!?…:]$/.test(v));
  };
  let count = 0;
  for (const f of files) {
    const text = readFileSync(f, 'utf8');
    const svelte = f.endsWith('.svelte');
    const prefix = svelte ? '' : '<script lang="ts">';
    let ast;
    try {
      ast = parse(prefix + text + (svelte ? '' : '</script>'), { modern: true });
    } catch (e) {
      console.log(`${relative(root, f)}: could not parse (${e.message})`);
      continue;
    }
    const lineOf = (pos) => text.slice(0, Math.max(0, pos - prefix.length)).split('\n').length;
    const hits = new Map();
    const hit = (pos, what) => {
      const l = lineOf(pos);
      hits.set(l, [...(hits.get(l) ?? []), what]);
    };
    const calleeName = (c) => (c?.type === 'Identifier' ? c.name : c?.type === 'MemberExpression' ? (c.property?.name ?? '') : '');
    const isConsole = (c) => c?.type === 'MemberExpression' && c.object?.name === 'console';
    const walk = (node, parent, ctx) => {
      if (!node || typeof node !== 'object') return;
      if (Array.isArray(node)) return node.forEach((n) => walk(n, parent, ctx));
      if (!node.type) return;
      if (node.type === 'StyleSheet' || node.type === 'ImportDeclaration' || node.type === 'TSTypeAnnotation' || node.type === 'TSTypeAliasDeclaration' || node.type === 'TSInterfaceDeclaration' || node.type === 'TSLiteralType') return;
      let c = ctx;
      if (node.type === 'CallExpression' || node.type === 'NewExpression') {
        if (isConsole(node.callee) || keyCalls.has(calleeName(node.callee))) c = { ...ctx, skip: true };
      }
      if (node.type === 'BinaryExpression' && /^[!=]==?$/.test(node.operator)) c = { ...ctx, skip: true };
      if (node.type === 'SwitchCase') walk(node.consequent, node, ctx);
      if (node.type === 'SwitchCase') return;
      if (node.type === 'Text' && parent?.type !== 'Attribute' && !ctx.attr) {
        if (/[A-Za-z]{3,}/.test(node.data) && node.data.trim()) hit(node.start, node.data.trim());
        return;
      }
      if (node.type === 'Attribute') {
        if (skipAttr.test(node.name) || node.name.startsWith('on') || node.name.startsWith('bind:') || node.name.startsWith('class:') || node.name.startsWith('style:') || node.name.startsWith('use:')) {
          if (Array.isArray(node.value)) walk(node.value.filter((v) => v.type !== 'Text'), node, ctx);
          return;
        }
        if (Array.isArray(node.value)) for (const v of node.value) if (v.type === 'Text' && /[A-Za-z]{2,}/.test(v.data)) hit(v.start, `${node.name}="${v.data}"`);
        if (Array.isArray(node.value)) walk(node.value.filter((v) => v.type !== 'Text'), node, { ...ctx, attr: true });
        else walk(node.value, node, { ...ctx, attr: true });
        return;
      }
      if (!c.skip && node.type === 'Literal' && typeof node.value === 'string' && parent?.type !== 'Property' + '' ) {
        if (looksHuman(node.value)) hit(node.start, JSON.stringify(node.value));
      } else if (!c.skip && node.type === 'Literal' && typeof node.value === 'string' && parent?.type === 'Property' && parent.value === node) {
        if (looksHuman(node.value)) hit(node.start, JSON.stringify(node.value));
      }
      if (!c.skip && node.type === 'TemplateLiteral') {
        const joined = node.quasis.map((q) => q.value.cooked ?? '').join('…');
        if (looksHuman(joined.replace(/…/g, ' x '))) hit(node.start, '`' + joined + '`');
      }
      for (const [k, v] of Object.entries(node)) {
        if (k === 'parent' || k === 'loc' || k === 'metadata' || k === 'name_loc' || k === 'start' || k === 'end') continue;
        if (node.type === 'Property' && k === 'key' && !node.computed) continue;
        if (node.type === 'MemberExpression' && k === 'property' && !node.computed) continue;
        if (v && typeof v === 'object') walk(v, node, c);
      }
    };
    walk(ast.instance?.content, null, {});
    walk(ast.module?.content, null, {});
    walk(ast.fragment, null, {});
    for (const [line, what] of [...hits].sort((a, b) => a[0] - b[0])) {
      count++;
      console.log(`${relative(root, f)}:${line}: ${what.join('  |  ').slice(0, 200)}`);
    }
  }
  console.log(`${count} line(s) to review`);
}

// ------------------------------------------------------------------ main

if (args.includes('--strings')) {
  const paths = args.filter((a) => !a.startsWith('--'));
  // Developer-only: the mock backend stands in for the core, the smoke test and the
  // prompt demo never run for users (docs/i18n.md).
  const devOnly = /\/lib\/(mock|smoke|promptDemo)\.ts$/;
  const files = (paths.length ? paths.flatMap((p) => (statSync(p).isDirectory() ? walk(p) : [p])) : walk(src)).filter((f) => !devOnly.test(f) || paths.includes(f));
  await scanStrings(files);
} else {
  const langs = loadLocales();
  if (!langs.en) {
    console.error('✗ no src/locales/en');
    process.exit(1);
  }
  const problems = checkLocales(langs) + checkCode(langs);
  const total = langs.en.size;
  if (problems) {
    console.error(`${problems} problem(s); ${total} English keys`);
    process.exitCode = 1;
  } else {
    console.log(`✓ ${Object.keys(langs).join(', ')}: ${total} keys each, all keys in code exist`);
  }
}
