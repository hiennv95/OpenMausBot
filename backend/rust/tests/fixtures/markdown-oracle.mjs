// Pinned Node's Markdown readers for the differential corpus. verification/with-upstream.mjs copies this file into the
// pinned tree, so the imports below resolve to pinned Node's own modules and its installed mdast-util-from-markdown.
import { fromMarkdown } from "mdast-util-from-markdown";
import { windowsPathDestinations } from "../../../../shared/markdown-windows-paths.ts";
import { linkPlainPaths } from "../../../../shared/markdown-plain-paths.ts";
import { closeUnfinishedCodeFence } from "../../../../shared/markdown-code-fence.ts";
import { messageAttachmentName, messageImageTargetAt, messageReferencesFile } from "../../../../server/message-file.ts";

function walk(node, visit) {
  const pending = [node];
  while (pending.length > 0) {
    const current = pending.pop();
    visit(current);
    const children = current.children ?? [];
    for (let index = children.length - 1; index >= 0; index -= 1) pending.push(children[index]);
  }
}

/** server/message-file.ts `renderedMarkdownTargets`, which pinned Node does not export. */
export function renderedTargets(markdown, plainPaths) {
  const definitions = new Map();
  const links = [];
  const references = [];
  const tree = fromMarkdown(markdown, { mdastExtensions: [windowsPathDestinations] });
  if (plainPaths) linkPlainPaths(tree, markdown);
  walk(tree, (node) => {
    if (node.type === "definition" && node.identifier && node.url) {
      if (!definitions.has(node.identifier)) definitions.set(node.identifier, node.url);
    } else if ((node.type === "link" || node.type === "image") && node.url) {
      links.push(node.url);
    } else if ((node.type === "linkReference" || node.type === "imageReference") && node.identifier) {
      references.push(node.identifier);
    }
  });
  for (const identifier of references) {
    const target = definitions.get(identifier);
    if (target) links.push(target);
  }
  return links;
}

/** The HTML values `messageAttachmentName` tests: every html node alone on its lines. */
export function standaloneHtml(text) {
  const found = [];
  walk(fromMarkdown(text), (node) => {
    if (node.type !== "html" || !node.value || !node.position) return;
    const start = node.position.start.offset;
    const end = node.position.end.offset;
    const lineStart = text.lastIndexOf("\n", start - 1) + 1;
    const nextLine = text.indexOf("\n", end);
    const lineEnd = nextLine < 0 ? text.length : nextLine;
    if (text.slice(lineStart, start).trim() || text.slice(end, lineEnd).trim()) return;
    found.push(node.value);
  });
  return found;
}

/** Offsets (UTF-16) where an image or image reference starts, for `messageImageTargetAt`. */
export function imageOffsets(text) {
  const offsets = [];
  walk(fromMarkdown(text, { mdastExtensions: [windowsPathDestinations] }), (node) => {
    if ((node.type === "image" || node.type === "imageReference") && node.position) offsets.push(node.position.start.offset);
  });
  return offsets;
}

export { closeUnfinishedCodeFence, messageAttachmentName, messageImageTargetAt, messageReferencesFile };
