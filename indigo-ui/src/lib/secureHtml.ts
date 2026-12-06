import DOMPurify from "dompurify";
import { marked } from "marked";

const escapeHtml = (text: string) =>
  text.replace(
    /[&<>\"']/g,
    (char) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[
        char
      ]!,
  );
export function sanitizeHtml(html: string): string {
  if (typeof window === "undefined") return escapeHtml(html);
  return DOMPurify.sanitize(html, {
    USE_PROFILES: { html: true },
    FORBID_TAGS: [
      "img",
      "style",
      "form",
      "input",
      "textarea",
      "button",
      "select",
      "iframe",
      "object",
      "embed",
      "video",
      "audio",
    ],
    FORBID_ATTR: ["style", "id", "name", "target"],
    ALLOW_DATA_ATTR: false,
    SANITIZE_NAMED_PROPS: true,
  });
}
export function sanitizeMarkdown(markdown: string): string {
  return sanitizeHtml(
    marked.parse(markdown, { gfm: true, breaks: true, async: false }) as string,
  );
}
export function isValidUrl(value: string): boolean {
  try {
    return ["http:", "https:"].includes(
      new URL(
        value,
        typeof window === "undefined"
          ? "http://localhost"
          : window.location.origin,
      ).protocol,
    );
  } catch {
    return false;
  }
}
export function createSecureHtml(
  content: string,
  options: { allowMarkdown?: boolean; maxContentLength?: number } = {},
): string {
  const text = content.slice(0, options.maxContentLength || 1000000);
  return options.allowMarkdown ? sanitizeMarkdown(text) : sanitizeHtml(text);
}
