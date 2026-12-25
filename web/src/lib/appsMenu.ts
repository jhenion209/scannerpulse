// A site that runs other pages beside this one can link them from the top bar:
// its reverse proxy serves `/_apps/menu.js`, a module that defines the element
// <apps-menu>. Without that file the element stays empty and takes no room.

const MENU = '/_apps/menu.js';

/** Loads the site's menu, when it has one. */
export function loadAppsMenu() {
  import(/* @vite-ignore */ MENU).catch(() => {});
}
