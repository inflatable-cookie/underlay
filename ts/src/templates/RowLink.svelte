<script lang="ts">
  import type { Snippet } from "svelte";
  import { handleRowLinkClick } from "./row-link";

  interface Props {
    href: string;
    /** Accessible name. Defaults to the text of the content. */
    label?: string | null;
    /** Used when there is no label and the content has no text. */
    fallbackLabel?: string;
    navigate?: (href: string) => unknown;
    /** Replaces the default underlined link styling. */
    class?: string;
    children: Snippet;
  }

  let {
    href,
    label = null,
    fallbackLabel,
    navigate,
    class: className = "underlay-row-link--underlined",
    children
  }: Props = $props();

  const INTERACTIVE = [
    "a[href]",
    "button",
    "input",
    "select",
    "textarea",
    "summary",
    "label",
    "iframe",
    "audio[controls]",
    "video[controls]",
    '[tabindex]:not([tabindex="-1"])',
    '[role="button"]',
    '[role="link"]',
    '[role="checkbox"]',
    '[role="switch"]',
    '[role="menuitem"]',
    '[role="combobox"]'
  ].join(",");

  let content = $state<HTMLAnchorElement | null>(null);
  // "wrap": the content is the link. "separate": the content has its own
  // controls, so the link sits beside it. "own": the content already links here.
  let mode = $state<"wrap" | "separate" | "own">("wrap");
  let hasText = $state(true);

  // Custom cells are opaque snippets, so look at what they rendered. The anchor
  // stays in place and only loses its href, which keeps the content mounted.
  $effect(() => {
    const node = content;
    const target = href;
    if (!node) return;

    const inspect = () => {
      const links = Array.from(node.querySelectorAll("a[href]"));
      if (links.some((link) => link.getAttribute("href") === target)) mode = "own";
      else mode = node.querySelector(INTERACTIVE) ? "separate" : "wrap";
      hasText = Boolean(node.textContent?.trim());
    };

    inspect();
    const observer = new MutationObserver(inspect);
    observer.observe(node, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
      attributeFilter: ["href", "tabindex", "role"]
    });
    return () => observer.disconnect();
  });

  const name = $derived(label || (hasText ? undefined : fallbackLabel));
</script>

<a
  bind:this={content}
  href={mode === "wrap" ? href : undefined}
  class={mode === "wrap" ? `underlay-row-link ${className}` : "underlay-row-link__content"}
  aria-label={mode === "wrap" ? name : undefined}
  onclick={mode === "wrap" ? (event) => handleRowLinkClick(event, href, navigate) : undefined}
>{@render children()}</a>
{#if mode === "separate"}
  <a
    {href}
    class="underlay-row-link underlay-row-link--underlined underlay-row-link--separate"
    aria-label={`View ${label || fallbackLabel || href}`}
    onclick={(event) => handleRowLinkClick(event, href, navigate)}
  >View</a>
{/if}

<style>
  .underlay-row-link {
    display: inline-block;
    max-width: 100%;
    border-radius: 0.25rem;
    color: inherit;
  }

  .underlay-row-link--underlined {
    text-decoration: underline;
    text-decoration-color: color-mix(in srgb, currentColor 40%, transparent);
    text-underline-offset: 0.2em;
  }

  .underlay-row-link--underlined:hover,
  .underlay-row-link--underlined:focus-visible {
    text-decoration-color: currentColor;
  }

  .underlay-row-link:focus-visible {
    outline: 2px solid var(--poodle-color-accent-focusRing, var(--underlay-color-accent, #14b8a6));
    outline-offset: 2px;
  }

  .underlay-row-link--separate {
    margin-inline-start: 0.5rem;
    font-size: 0.8125rem;
  }

  .underlay-row-link__content {
    display: contents;
  }
</style>
