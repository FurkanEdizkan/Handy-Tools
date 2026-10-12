<script lang="ts">
  /* App shell — sidebar + main column (topbar · scrolling page · dock).
     The htools-gui design; the OS / browser provides the window chrome. */
  import { onMount, type Snippet } from 'svelte';
  import { push, router } from 'svelte-spa-router';
  import Sidebar from './Sidebar.svelte';
  import Topbar from './Topbar.svelte';
  import Dock from './Dock.svelte';
  import NotificationStack from './components/NotificationStack.svelte';
  import { startJobsFeed } from './stores/jobs';
  import { subscribeJobsForFailures } from './stores/notifications';
  import { isCompactViewport, sidebarOpen, closeSidebar } from './stores/viewport';
  import { initialFiles, onOpenFiles } from './native';
  import { routeOpenFiles } from './stores/openfiles';

  interface Props {
    children?: Snippet;
  }
  let { children }: Props = $props();

  // One live job feed for the whole app — the dock, sidebar badge, Jobs page
  // and mascot all read the shared `jobs` store.
  onMount(() => {
    const ac = startJobsFeed();
    // Subscribe AFTER the feed so the initial snapshot replay seeds the
    // popup subscriber's "last seen status" map without firing spurious
    // failure popups for jobs that already failed before this session.
    const unsubFailures = subscribeJobsForFailures();
    // Desktop: route files dropped on the window / opened with the app.
    const route = (paths: string[]) => routeOpenFiles(paths, push);
    const unsubOpen = onOpenFiles(route);
    void initialFiles().then(route);
    return () => {
      ac.abort();
      unsubFailures();
      unsubOpen();
    };
  });

  // Auto-close the compact-viewport drawer on every navigation so it doesn't
  // linger over the page the user just opened.
  let lastLocation = router.location;
  $effect(() => {
    if (router.location !== lastLocation) {
      lastLocation = router.location;
      closeSidebar();
    }
  });
</script>

<div class="shell">
  <Sidebar />
  <div class="main-col">
    <Topbar />
    <div class="main-scroll">
      {@render children?.()}
    </div>
    <Dock />
  </div>
  {#if $isCompactViewport && $sidebarOpen}
    <div
      class="shell-backdrop"
      role="button"
      tabindex="0"
      aria-label="Close sidebar"
      onclick={closeSidebar}
      onkeydown={(e) => (e.key === 'Enter' || e.key === ' ' || e.key === 'Escape') && closeSidebar()}
    ></div>
  {/if}
  <NotificationStack />
</div>
