import { ru } from '../src/i18n.ts';

// Resolve only referenced labels for legacy source-level layout assertions.
export function russianSource(source) {
  return source.replace(/\{tr\("(\w+)"\)\}/g, (_, key) => ru[key])
    .replace(/tr\("(\w+)"\)/g, (_, key) => JSON.stringify(ru[key]))
    .replace(/tr\("(\w+)",/g, (_, key) => `tr(${JSON.stringify(ru[key])},`);
}
