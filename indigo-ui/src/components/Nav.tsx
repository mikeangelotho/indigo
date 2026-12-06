import { A, useLocation } from "@solidjs/router";
import { createSignal, For, Show, onMount, onCleanup } from "solid-js";
import {
  Activity,
  ArrowUpRight,
  Box,
  Cable,
  ChevronDown,
  Cpu,
  Menu,
  MessageSquare,
  Network,
  X,
} from "lucide-solid";
import { settingsStore } from "~/lib/settingsStore";
import { useHubStatus } from "~/lib/useHubStatus";
import HubManager from "./HubManager";

export default function Nav() {
  const location = useLocation();
  const [mobileOpen, setMobileOpen] = createSignal(false);
  const [hubOpen, setHubOpen] = createSignal(false);
  onMount(() => {
    const closeNavigation = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMobileOpen(false);
    };
    document.addEventListener("keydown", closeNavigation);
    onCleanup(() => document.removeEventListener("keydown", closeNavigation));
  });
  const { isHubOnline } = useHubStatus();
  const links = [
    { href: "/", label: "Overview", icon: Activity },
    { href: "/nodes", label: "Compute nodes", icon: Cpu },
    { href: "/models", label: "Model library", icon: Box },
    { href: "/chat", label: "Playground", icon: MessageSquare },
    { href: "/connect", label: "Connect a client", icon: Cable },
  ];
  const active = (path: string) =>
    location.pathname === path ||
    (path !== "/" && location.pathname.startsWith(path));
  return (
    <>
      <a class="skip-link" href="#main-content">
        Skip to content
      </a>
      <header class="mobile-header">
        <A class="brand" href="/">
          <span class="brand-symbol">
            <Network size={19} />
          </span>{" "}
          indigo<span class="brand-dot">.</span>
        </A>
        <button
          class="icon-button"
          aria-label={mobileOpen() ? "Close navigation" : "Open navigation"}
          aria-expanded={mobileOpen()}
          aria-controls="main-nav"
          onClick={() => setMobileOpen(!mobileOpen())}
        >
          <Show when={mobileOpen()} fallback={<Menu size={21} />}>
            <X size={21} />
          </Show>
        </button>
      </header>
      <Show when={mobileOpen()}>
        <button
          class="nav-scrim"
          aria-label="Close navigation"
          onClick={() => setMobileOpen(false)}
        />
      </Show>
      <aside class={`app-sidebar ${mobileOpen() ? "is-open" : ""}`}>
        <A class="brand" href="/" onClick={() => setMobileOpen(false)}>
          <span class="brand-symbol">
            <Network size={21} />
          </span>{" "}
          indigo<span class="brand-dot">.</span>
        </A>
        <div class="sidebar-caption">Inference workspace</div>
        <nav id="main-nav" aria-label="Main navigation" class="nav-links">
          <For each={links}>
            {(link) => (
              <A
                href={link.href}
                end={link.href === "/"}
                class={`nav-link ${active(link.href) ? "active" : ""}`}
                aria-current={active(link.href) ? "page" : undefined}
                onClick={() => setMobileOpen(false)}
              >
                <link.icon size={19} />
                <span>{link.label}</span>
                <Show when={active(link.href)}>
                  <span class="nav-active-mark" />
                </Show>
              </A>
            )}
          </For>
        </nav>
        <div class="sidebar-note">
          <span class="eyebrow">Your hardware. Your models.</span>
          <p>
            One endpoint for inference across your local and network workers.
          </p>
          <A href="/connect">
            Set up your harness <ArrowUpRight size={14} />
          </A>
        </div>
        <div class="sidebar-bottom">
          <div class="hub-picker-wrap">
            <button
              class="hub-picker"
              aria-expanded={hubOpen()}
              onClick={() => setHubOpen(!hubOpen())}
            >
              <span
                class={`status-dot ${isHubOnline() === true ? "online" : isHubOnline() === false ? "offline" : "pending"}`}
              />
              <span>
                <strong>Active hub</strong>
                <small>
                  {settingsStore.activeHub.replace(/^https?:\/\//, "")}
                </small>
              </span>
              <ChevronDown size={16} />
            </button>
            <Show when={hubOpen()}>
              <HubManager onClose={() => setHubOpen(false)} />
            </Show>
          </div>
          <div class="sidebar-footer">
            <span>Local inference</span>
            <A href="/about">About</A>
          </div>
        </div>
      </aside>
    </>
  );
}
