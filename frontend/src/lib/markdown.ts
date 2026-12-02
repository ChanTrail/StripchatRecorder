import DOMPurify from "dompurify";
import { marked } from "marked";

/** Render external Markdown as HTML safe to insert into the page. */
export function renderMarkdown(markdown: string): string {
	const html = marked.parse(markdown, { async: false });
	return DOMPurify.sanitize(html, { USE_PROFILES: { html: true } });
}
