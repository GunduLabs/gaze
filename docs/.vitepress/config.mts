// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

import { defineVersionedConfig } from "@viteplus/versions";
import { createHighlighter } from "shiki";
import { withMermaid } from "vitepress-plugin-mermaid";
import fs from "node:fs";
import path from "node:path";

const INSTALL_CMD = "curl -fsSL https://gaze.gundulabs.com/install.sh | sh";

const vueCompilerFs = {
  fileExists: fs.existsSync,
  readFile: (file: string) => fs.readFileSync(file, "utf8"),
  realpath: fs.realpathSync,
};

const highlightedInstall = await createHighlighter({
  themes: ["github-light", "github-dark"],
  langs: ["bash"],
}).then((hl) =>
  hl.codeToHtml(INSTALL_CMD, {
    lang: "bash",
    themes: { light: "github-light", dark: "github-dark" },
    defaultColor: false,
  }),
);

export default withMermaid(defineVersionedConfig({
  vue: {
    script: { fs: vueCompilerFs },
  },
  vite: {
    plugins: [
      {
        name: "install-highlight",
        resolveId(id) {
          if (id === "virtual:install-highlight") return id;
        },
        load(id) {
          if (id === "virtual:install-highlight")
            return `export const html = ${JSON.stringify(highlightedInstall)}; export const command = ${JSON.stringify(INSTALL_CMD)};`;
        },
      },
    ],
  },
  buildEnd(siteConfig) {
    const currentGuide = path.join(siteConfig.outDir, "main", "guide");
    const legacyGuide = path.join(siteConfig.outDir, "guide");
    fs.mkdirSync(legacyGuide, { recursive: true });
    for (const filename of fs.readdirSync(currentGuide).filter((name) => name.endsWith(".html"))) {
      const destination = path.join(legacyGuide, filename);
      const target = `${siteConfig.base ?? "/"}main/guide/${filename}`;
      fs.writeFileSync(destination, `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="refresh" content="0;url=${target}"><link rel="canonical" href="${target}"><title>Page moved</title></head><body><script>location.replace(${JSON.stringify(target)} + location.search + location.hash)</script><a href="${target}">Continue to the current guide</a></body></html>\n`);
    }
  },
  ignoreDeadLinks: false,
  title: "Gaze",
  description: "Facial authentication for Linux",
  head: [
    ["link", { rel: "icon", type: "image/svg+xml", href: "/favicon.svg" }],
  ],
  lastUpdated: true,
  sitemap: {
    hostname: "https://gaze.gundulabs.com",
  },
  versionsConfig: {
    current: "main",
    versionSwitcher: false,
  },
  themeConfig: {
    search: {
      provider: "local",
    },
    outline: {
      level: [2, 3],
    },
    editLink: {
      pattern: "https://github.com/GunduLabs/gaze/edit/main/docs/:path",
      text: "Edit this page on GitHub",
    },
    logo: "/favicon.svg",
    nav: [
      { text: "Home", link: "/" },
      { text: "Guide", link: "/guide/getting-started" },
      { component: "VersionSwitcher" },
    ],

    sidebar: [
      {
        text: "Guide",
        items: [
          { text: "Getting Started", link: "/guide/getting-started" },
          { text: "Installation", link: "/guide/installation" },
          { text: "Nix & NixOS", link: "/guide/nixos" },
          { text: "Development", link: "/guide/development" },
          { text: "Contributing", link: "/guide/contributing" },
          {
            text: "Authentication",
            items: [
              { text: "PAM", link: "/guide/pam" },
              { text: "GNOME Extension", link: "/guide/gnome" },
              { text: "Cinnamon Extension", link: "/guide/cinnamon" },
              { text: "KDE Plasma", link: "/guide/kde" },
              { text: "Hyprland (hyprlock)", link: "/guide/hyprland" },
              { text: "Omarchy", link: "/guide/omarchy" },
              { text: "LightDM", link: "/guide/lightdm" },
              { text: "greetd", link: "/guide/greetd" },
              { text: "Console Login (TTY)", link: "/guide/console" },
            ],
          },
          { text: "GUI Guide", link: "/guide/gui" },
          { text: "CLI Guide", link: "/guide/cli" },
          { text: "Configuration", link: "/guide/configuration" },
          { text: "Hardware Acceleration", link: "/guide/acceleration" },
          { text: "Uninstallation", link: "/guide/uninstallation" },
          { text: "Troubleshooting", link: "/guide/troubleshooting" },
          { text: "How Gaze Works", link: "/guide/how-it-works" },
          { text: "Comparison", link: "/guide/comparison" },
        ],
      },
    ],

    socialLinks: [
      { icon: "github", link: "https://github.com/GunduLabs/gaze" },
    ],
  },
}));
