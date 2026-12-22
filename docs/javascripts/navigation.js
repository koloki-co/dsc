// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

// Zensical adds the button before the code in reading order. Identify the
// operation, including any final flags, when navigating directly by button.
document.addEventListener("DOMContentLoaded", () => {
  // Keep the return link in the reading flow so it cannot cover a command.
  const article = document.querySelector("article.md-typeset");
  if (article && document.querySelector("#__skip")) {
    const top = document.createElement("a");
    top.href = "#__skip";
    top.textContent = "Back to top";
    article.append(top);
  }
  for (const button of document.querySelectorAll('article button[data-md-type="copy"]')) {
    const code = button.closest("pre")?.querySelector("code");
    if (!code) continue;
    const lines = code.textContent.replace(/\\\n/g, "").split("\n").map(line => line.trim())
      .filter(line => line && !line.startsWith("#"));
    const config = code.closest(".language-toml, .language-yaml");
    const command = lines.join(" ");
    const preview = /\bdsc\b.*\s(?:-n|--dry-run)(?:\s|$)/.test(command);
    const label = config ? `configuration starting with ${lines[0]}` :
      `${preview ? "preview " : ""}${command}`;
    button.setAttribute("aria-label", `Copy to clipboard: ${label}`);
  }
});

// Zensical uses checkbox labels for compact navigation. Keep the theme's
// click handlers and expose the same controls to keyboard users.
(() => {
  const drawer = document.querySelector("#__drawer");
  const sidebar = document.querySelector(".md-sidebar--primary");
  const trigger = document.querySelector('header label[for="__drawer"]');
  if (!drawer || !sidebar || !trigger) return;

  const compact = matchMedia("(max-width: 76.234375em)");
  const narrow = matchMedia("(max-width: 59.984375em)");
  const toc = document.querySelector(".md-sidebar--secondary .md-sidebar__inner");
  const contents = document.querySelector(".md-sidebar-button");
  const sections = sidebar.querySelectorAll('label.md-nav__link[for^="__nav_"]');

  function keyboardButton(label) {
    label.tabIndex = 0;
    label.setAttribute("role", "button");
    label.addEventListener("keydown", event => {
      if (event.key !== "Enter" && event.key !== " ") return;
      event.preventDefault();
      // Zensical also clicks the focused label on Enter at document level.
      event.stopPropagation();
      label.click();
    });
  }

  keyboardButton(trigger);
  sidebar.id = "site-navigation";
  trigger.setAttribute("aria-controls", sidebar.id);
  const search = document.querySelector('header label[for="__search"]');
  if (search) keyboardButton(search);

  for (const section of sections) {
    keyboardButton(section);
    section.control.addEventListener("change", sync);
  }

  if (contents && toc) {
    keyboardButton(contents);
    contents.setAttribute("aria-label", "On this page");
    toc.id = "page-navigation";
    contents.setAttribute("aria-controls", toc.id);
    contents.control.addEventListener("change", sync);
    // The theme also dismisses the contents panel by clearing the checkbox
    // directly on outside clicks, without a change event.
    document.addEventListener("click", sync);
  }

  function sync() {
    sidebar.inert = compact.matches && !drawer.checked;
    trigger.setAttribute("aria-expanded", String(drawer.checked));
    for (const section of sections) {
      section.tabIndex = compact.matches ? 0 : -1;
      if (compact.matches) {
        section.setAttribute("role", "button");
        section.setAttribute("aria-expanded", String(section.control.checked));
      } else {
        section.removeAttribute("role");
        section.removeAttribute("aria-expanded");
      }
    }
    if (contents && toc) {
      toc.inert = narrow.matches && !contents.control.checked;
      contents.setAttribute("aria-expanded", String(contents.control.checked));
    }
  }

  drawer.addEventListener("change", () => {
    sync();
    if (drawer.checked) sidebar.querySelector("a")?.focus({ preventScroll: true });
    else trigger.focus({ preventScroll: true });
  });
  document.addEventListener("keydown", event => {
    if (event.key !== "Escape") return;
    if (compact.matches && drawer.checked) drawer.click();
    else if (narrow.matches && contents?.control.checked) {
      contents.control.click();
      contents.focus({ preventScroll: true });
    }
  }, true);
  document.addEventListener("focusin", event => {
    if (compact.matches && drawer.checked && !sidebar.contains(event.target) && event.target !== trigger) {
      drawer.checked = false;
      sync();
    }
  });
  compact.addEventListener("change", sync);
  narrow.addEventListener("change", sync);
  sync();
})();
