import { expect, test } from '@playwright/test';
import { ASSOCIATE, freshStorage, signIn } from './admin';

// The admin page's Timeline export area. The server's answer is stood in
// for: what is checked is the request the form sends.

test.beforeEach(async ({ page }) => freshStorage(page));

test('the ticked talkgroups and the range are sent with the session token, and the zip is saved', async ({ page }) => {
  const asked: { body: Record<string, unknown>; csrf: string | undefined }[] = [];
  await page.route('**/api/export/timeline', (route) => {
    asked.push({ body: route.request().postDataJSON(), csrf: route.request().headers()['x-csrf-token'] });
    return route.fulfill({
      status: 200, contentType: 'application/zip', body: 'zip',
      headers: { 'content-disposition': 'attachment; filename="timeline.zip"' },
    });
  });
  await signIn(page, '#timeline');
  await page.getByRole('checkbox', { name: /Metro Fire Dispatch/ }).check();
  await page.getByLabel('From').fill('2026-11-10T08:00');
  await page.getByLabel('Until').fill('2026-11-10T10:00');
  const download = page.waitForEvent('download');
  await page.getByRole('button', { name: 'Download the timeline (zip)' }).click();
  expect((await download).suggestedFilename()).toBe('timeline.zip');
  expect(asked).toHaveLength(1);
  expect(asked[0].body.talkgroups).toMatch(/^\d+$/);
  expect(asked[0].body.from).toMatch(/^2026-11-10T\d\d:00:00\.000Z$/);
  expect(asked[0].csrf).toBeTruthy();
});

test('without an until time nothing is sent and the form says why', async ({ page }) => {
  let sent = 0;
  await page.route('**/api/export/timeline', (route) => {
    sent += 1;
    return route.abort();
  });
  await signIn(page, '#timeline');
  await page.getByRole('checkbox', { name: /Metro Fire Dispatch/ }).check();
  await page.getByLabel('From').fill('2026-11-10T08:00');
  await page.getByRole('button', { name: 'Download the timeline (zip)' }).click();
  await expect(page.getByRole('alert')).toHaveText('Not made: Set a from and an until time.');
  expect(sent).toBe(0);
});

test('an associate is told only a super admin may export a timeline', async ({ page }) => {
  await signIn(page, '#timeline', ASSOCIATE);
  await expect(page.getByText('Only a super admin may export a timeline.')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Download the timeline (zip)' })).toHaveCount(0);
});
