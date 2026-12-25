import { expect, test, type Page } from '@playwright/test';
import { freshStorage, signIn } from './admin';

// The site's own menu in the top bar: loaded from /_apps/menu.js, which only a
// reverse proxy serves. A stand-in plays the proxy here.

const withMenu = (page: Page) =>
  page.route('**/_apps/menu.js', (route) =>
    route.fulfill({
      contentType: 'text/javascript',
      body: "customElements.define('apps-menu', class extends HTMLElement { connectedCallback() { this.innerHTML = '<button>Other sites</button>'; } });",
    }));

test.beforeEach(async ({ page }) => freshStorage(page));

test('the menu shows in both top bars when the site serves one', async ({ page }) => {
  await withMenu(page);
  await page.goto('/');
  await expect(page.locator('header.bar').getByRole('button', { name: 'Other sites' })).toBeVisible();
  await signIn(page, '#settings');
  await expect(page.locator('header.bar').getByRole('button', { name: 'Other sites' })).toBeVisible();
});

test('without one, nothing shows and the page works', async ({ page }) => {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.goto('/');
  await expect(page.locator('header.bar')).toBeVisible();
  await expect(page.locator('apps-menu')).toBeHidden();
  expect(errors).toEqual([]);
});
