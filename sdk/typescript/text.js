/** Text helpers shared by the client and the Memory class; not part of the package's interface. */

/** At most `limit` UTF-8 bytes of `text`, cut on a character boundary (the
 * Python client's _clip). A project's name is at most 150 bytes, its key 200. */
export function clipUtf8(text, limit) {
  const bytes = new TextEncoder().encode(text);
  if (bytes.length <= limit) return text;
  let end = limit;
  while (end > 0 && (bytes[end] & 0xc0) === 0x80) end--;
  return new TextDecoder().decode(bytes.subarray(0, end));
}

// The characters Python's str.isspace() accepts. JavaScript's \s differs in a few, and a memory's
// id is a digest of the trimmed text, which has to be the same in both SDKs.
const SPACE = "\\t-\\r\\x1c-\\x20\\x85\\xa0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000";
const ENDS = new RegExp(`^[${SPACE}]+|[${SPACE}]+$`, "g");
const RUN = new RegExp(`[${SPACE}]+`, "g");

/** Python's str.strip(). */
export const strip = text => text.replace(ENDS, "");
/** Whether any character is white space. */
export const hasSpace = text => text.search(RUN) >= 0;
/** `text` with every run of white space, line breaks included, as one blank. */
export const oneLine = text => strip(text).replace(RUN, " ");
