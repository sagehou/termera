// SPDX-License-Identifier: GPL-3.0-only

import { expect, test } from '@playwright/test';

test.use({ locale: 'zh-CN' });

test('switches immediately, keeps an explicit choice, and restores the environment default', async ({ page }) => {
  await page.goto('/');
  await expect(page.locator('html')).toHaveAttribute('lang', 'zh-Hans');
  await expect(page.getByRole('heading', { name: '设置' })).toBeVisible();
  await expect(page.getByText('2026年12月2日', { exact: false })).toBeVisible();
  await page.keyboard.press('Tab');
  await expect(page.getByLabel('界面语言')).toBeFocused();

  await page.getByLabel('界面语言').selectOption('en');
  await expect(page.getByLabel('Language')).toBeFocused();
  await expect(page.locator('html')).toHaveAttribute('lang', 'en');
  await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible();
  await expect(page.getByText('1,234', { exact: false })).toBeVisible();
  await expect(page.getByText('Dec 2, 2026', { exact: false })).toBeVisible();

  await page.reload();
  await expect(page.getByLabel('Language')).toHaveValue('en');
  await page.getByLabel('Language').selectOption('');
  await expect(page.getByRole('heading', { name: '设置' })).toBeVisible();
  await page.reload();
  await expect(page.getByLabel('界面语言')).toHaveValue('');
});

test('pseudo-localized labels fit a narrow viewport', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 540 });
  await page.goto('/?pseudo=1');
  await expect(page.getByRole('heading', { name: '［Sééttííngs］' })).toBeVisible();
  await expect(page.getByRole('combobox', { name: '［Láángúúáágéé］' })).toBeVisible();
  const fits = await page.locator('main').evaluate(element => element.scrollWidth <= element.clientWidth);
  expect(fits).toBe(true);
});
