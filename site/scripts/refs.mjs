const REF = String.raw`(?:#\d+|D\d+|ADR-\d+|Phases? \d+\w*(?:–\d+\w*)?|[A-Z]\d+(?:[+–][A-Z]?\d+)*|\d+[a-z]|gap [A-Z]\d+)`;

/** Drops parenthesised references to decisions, plan phases and issues, which
 * mean nothing to a reader of the site. */
export function dropInternalRefs(text) {
  return text
    .replace(new RegExp(String.raw`\s*\(${REF}(?:,? ${REF})*\)`, "g"), "")
    .replace(new RegExp(String.raw`\(${REF}(?:, ${REF})*[,;] `, "g"), "(")
    .replace(new RegExp(String.raw`(?:, ${REF})+(?=[),;])`, "g"), "");
}
