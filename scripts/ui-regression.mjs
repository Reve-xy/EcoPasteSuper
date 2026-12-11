import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { createRequire } from "node:module";
import { join } from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const require = createRequire(
  new URL("../playwright/package.json", import.meta.url),
);
const { chromium } = require("playwright");
const configFile = fileURLToPath(
  new URL("../playwright/vite.config.ts", import.meta.url),
);

let browser;
let server;
let base;

before(async () => {
  server = await createServer({
    configFile,
    logLevel: "error",
    server: { host: "127.0.0.1", port: 0, strictPort: false },
  });
  await server.listen();
  base = `http://127.0.0.1:${server.httpServer.address().port}/`;
  browser = await chromium.launch({
    channel: process.env.ECO_UI_CHROMIUM_CHANNEL,
    headless: true,
  });
});

after(async () => {
  await browser?.close();
  await server?.close();
});

/** Each scenario gets a fresh page and an isolated Tauri fixture. */
async function withPage(path, viewport, run) {
  const page = await browser.newPage({ viewport });
  page.setDefaultTimeout(8_000);
  const errors = [];
  page.on("pageerror", (error) => {
    errors.push(error.message);
  });

  try {
    await page.goto(new URL(path, base).href);
    await run(page);
    assert.deepEqual(errors, []);
  } finally {
    await page.close();
  }
}

/** Save visual evidence only when the caller provides an output directory. */
async function screenshot(page, name) {
  const directory = process.env.ECO_UI_SCREENSHOTS;
  if (!directory) return;

  await mkdir(directory, { recursive: true });
  await page.screenshot({
    animations: "disabled",
    path: join(directory, name),
  });
}

test("image save folder can be selected, cancelled and reset", async () => {
  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 750, width: 980 },
    async (page) => {
      const folder = "C:\\EcoPaste export samples";
      await page.evaluate((value) => {
        const internals = window.__TAURI_INTERNALS__;
        const invoke = internals.invoke;
        const responses = [null, value];
        window.__imageDirectoryOptions = [];
        internals.invoke = (cmd, args) => {
          if (cmd === "plugin:dialog|open") {
            window.__imageDirectoryOptions.push(args.options);
            return Promise.resolve(responses.shift() ?? null);
          }
          return invoke(cmd, args);
        };
      }, folder);

      await page.getByRole("button", { exact: true, name: "操作" }).click();
      await page.getByRole("button", { exact: true, name: "快捷动作" }).click();
      const row = page.locator(
        '[data-preference-setting-id="actions.imageSaveDirectory"]',
      );
      const choose = row.getByRole("button", { name: "选择文件夹" });
      const reset = row.getByRole("button", { name: "使用默认" });
      const defaultFolder = row.getByText("系统下载目录", { exact: true });
      await defaultFolder.waitFor();
      await choose.click();
      await page.waitForFunction(() => {
        return window.__imageDirectoryOptions.length === 1;
      });
      await defaultFolder.waitFor();
      assert.equal(await reset.isDisabled(), true);

      await choose.click();
      await row.getByText(folder, { exact: true }).waitFor();
      await screenshot(page, "image-save-directory.png");
      await reset.click();
      await defaultFolder.waitFor();
      assert.deepEqual(
        await page.evaluate(() => {
          return window.__mockCommands
            .filter((call) => {
              return call.cmd === "update_settings";
            })
            .map((call) => {
              return call.args.patch.clipboard.content.imageSaveDirectory;
            });
        }),
        [folder, ""],
      );
      assert.equal(
        await page.evaluate(() => {
          return window.__imageDirectoryOptions.every((options) => {
            return options.directory && !options.multiple;
          });
        }),
        true,
      );
    },
  );
});

test("narrow clipboard keeps its search, filter and batch actions reachable", async () => {
  for (const [theme, layout] of [
    ["light", "classic"],
    ["dark", "sideNav"],
  ]) {
    await withPage(
      `?mock=1&theme=${theme}&layout=${layout}`,
      { height: 600, width: 360 },
      async (page) => {
        const search = page.getByRole("textbox", { name: "搜索剪贴板..." });
        await search.focus();
        await page.keyboard.press("Tab");
        assert.equal(
          await page.evaluate(() => {
            return document.activeElement.getAttribute("aria-label");
          }),
          "筛选",
        );
        await page.keyboard.press("Enter");
        await page.getByRole("combobox", { name: "内容类型" }).waitFor();
        await page.getByRole("button", { exact: true, name: "筛选" }).click();

        await page
          .getByRole("listbox")
          .getByRole("option")
          .first()
          .click({
            modifiers: ["Control"],
          });
        const bar = page.getByRole("region", { name: "批量操作" });
        for (const name of ["删除", "更多", "退出多选"]) {
          const bounds = await bar
            .getByRole("button", { exact: true, name })
            .boundingBox();
          assert.ok(
            bounds && bounds.x >= 0 && bounds.x + bounds.width <= 360,
            name,
          );
        }
        const more = bar.getByRole("button", { exact: true, name: "更多" });
        await more.click();
        await page.getByRole("menuitem", { name: "合并复制" }).waitFor();
        await screenshot(page, `clipboard-${theme}.png`);
        await page.keyboard.press("Escape");
        await bar.getByRole("button", { name: "退出多选" }).click();
        await bar.waitFor({ state: "hidden" });
      },
    );
  }
});

test("English batch actions remain usable at the default window width", async () => {
  await withPage(
    "?mock=1&lang=en-US",
    { height: 600, width: 360 },
    async (page) => {
      await page
        .getByRole("textbox", { name: "Search clipboard..." })
        .waitFor();
      await page
        .getByRole("listbox")
        .getByRole("option")
        .first()
        .click({
          modifiers: ["Control"],
        });
      const bar = page.getByRole("region", { name: "Batch actions" });
      await bar.getByRole("button", { exact: true, name: "More" }).focus();
      await page.keyboard.press("Enter");
      await page.getByRole("menuitem", { name: "Merge copy" }).waitFor();
      await screenshot(page, "clipboard-english.png");
      await page.keyboard.press("Escape");
      await bar.getByRole("button", { name: "Exit multi-select" }).click();
      await bar.waitFor({ state: "hidden" });
    },
  );
});

test("the group bar moves around the list while keeping the active category", async () => {
  await withPage(
    "?mock=1&textFilters=1",
    { height: 600, width: 360 },
    async (page) => {
      const groups = page.getByRole("navigation", { name: "剪贴板分组" });
      const list = page.getByRole("listbox");
      const richText = groups.getByRole("button", {
        exact: true,
        name: "富文本",
      });
      const search = page.getByRole("textbox", { name: "搜索剪贴板..." });
      const pin = page.getByRole("button", { name: "固定窗口" });
      await pin.click();
      const unpin = page.getByRole("button", { name: "取消固定" });
      await unpin.waitFor();
      assert.equal(await unpin.getAttribute("aria-pressed"), "true");
      await unpin.click();
      assert.deepEqual(
        await page.evaluate(() => {
          return window.__mockCommands
            .filter(({ cmd }) => cmd === "set_clipboard_window_pinned")
            .map(({ args }) => args.pinned);
        }),
        [true, false],
      );

      await page.evaluate(() => {
        return window.__TAURI_INTERNALS__.invoke("extend_paste_queue", {
          input: { ids: ["item-0"] },
        });
      });
      const headerControls = [
        search,
        page.getByRole("button", { exact: true, name: "筛选" }),
        page.getByRole("button", { name: "粘贴队列（1 项）" }),
        page.getByRole("button", { name: "未配置云端同步，点击前往设置" }),
        pin,
        page.getByRole("button", { name: "更多操作" }),
      ];
      await headerControls[2].waitFor();
      let previousRight = 0;
      for (const control of headerControls) {
        const bounds = await control.boundingBox();
        assert.ok(bounds && bounds.x > previousRight);
        previousRight = bounds.x + bounds.width;
      }
      assert.ok(previousRight <= 360);

      await search.fill("筛选样本");
      await richText.click();
      await page.getByText("共 3 项", { exact: true }).waitFor();
      await list.getByText("筛选样本 HTML", { exact: true }).waitFor();
      await list.getByText("筛选样本 RTF", { exact: true }).waitFor();

      for (const layout of ["classic", "sideNav", "right", "bottom"]) {
        await page.evaluate((layout) => {
          return window.__TAURI_INTERNALS__.invoke("update_settings", {
            patch: { clipboard: { display: { layout } } },
          });
        }, layout);

        await page.waitForFunction((layout) => {
          const bar = document
            .querySelector('nav[aria-label="剪贴板分组"]')
            ?.getBoundingClientRect();
          const records = document
            .querySelector('[role="listbox"]')
            ?.getBoundingClientRect();
          if (!bar || !records) return false;

          if (layout === "sideNav") return bar.right <= records.left;
          if (layout === "right") return bar.left >= records.right;
          if (layout === "bottom") return bar.top >= records.bottom;
          return bar.bottom <= records.top;
        }, layout);

        const bar = await groups.boundingBox();
        assert.ok(bar, layout);
        for (const name of ["文本", "图片", "富文本", "链接", "文件", "工作"]) {
          const button = groups.getByRole("button", { exact: true, name });
          const bounds = await button.boundingBox();
          assert.ok(
            bounds &&
              bounds.x >= bar.x &&
              bounds.x + bounds.width <= bar.x + bar.width,
            `${layout}: ${name}`,
          );
          assert.notEqual(
            await button
              .locator("i")
              .evaluate((icon) => getComputedStyle(icon).maskImage),
            "none",
            name,
          );
        }
        assert.equal(await richText.getAttribute("aria-pressed"), "true");
        assert.equal(await search.inputValue(), "筛选样本");
        await screenshot(page, `clipboard-groups-${layout}.png`);
      }

      await richText.click();
      assert.equal(await richText.getAttribute("aria-pressed"), "false");
      await list.getByText("筛选样本 普通文本", { exact: true }).waitFor();
    },
  );
});

test("appearance preferences save all four group bar positions", async () => {
  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 680, width: 960 },
    async (page) => {
      await page
        .locator("aside nav")
        .getByRole("button", { name: "界面" })
        .click();
      await page.getByRole("button", { name: "外观与语言" }).click();
      const row = page.locator(
        '[data-preference-setting-id="appearance.layout"]',
      );
      await row.getByText("分组栏位置", { exact: true }).waitFor();
      await row.getByTitle("默认", { exact: true }).waitFor();

      for (const [name, value] of [
        ["左侧", "sideNav"],
        ["右侧", "right"],
        ["底部", "bottom"],
        ["默认", "classic"],
      ]) {
        await row.getByRole("combobox").click();
        await page
          .locator(".ant-select-item-option-content")
          .getByText(name, { exact: true })
          .click();
        await row.getByTitle(name, { exact: true }).waitFor();
        await page.waitForFunction((value) => {
          return (
            window.__mockCommands.findLast(
              ({ cmd }) => cmd === "update_settings",
            )?.args.patch.clipboard?.display?.layout === value
          );
        }, value);
      }
    },
  );
});

test("initial list failure is retryable, and search can return empty or matching records", async () => {
  await withPage(
    "?mock=1&failList=1",
    { height: 600, width: 360 },
    async (page) => {
      await page.getByRole("button", { name: /^重\s*试$/ }).click();
      await page.getByText("共 30 项", { exact: true }).waitFor();
      const search = page.getByRole("textbox", { name: "搜索剪贴板..." });
      await search.fill("page-4");
      await page.getByText("共 1 项", { exact: true }).waitFor();
      await search.fill("no-match-ecopaste");
      await page.getByText("共 0 项", { exact: true }).waitFor();
    },
  );
});

test("link and rich-text filters combine with a group, source and keyword", async () => {
  await withPage(
    "?mock=1&textFilters=1&layout=sideNav",
    { height: 600, width: 420 },
    async (page) => {
      const filter = page.getByRole("button", { exact: true, name: "筛选" });
      const search = page.getByRole("textbox", { name: "搜索剪贴板..." });
      const group = page.getByRole("button", { exact: true, name: "工作" });
      const records = page
        .getByTestId("virtuoso-item-list")
        .getByRole("option");

      await group.click();
      await filter.click();
      await page.getByRole("combobox", { name: "内容类型" }).click();
      await page
        .locator(".ant-select-item-option-content")
        .filter({ hasText: /^链接$/ })
        .click();
      await page.getByRole("combobox", { name: "来源应用" }).click();
      await page
        .locator(".ant-select-item-option-content")
        .filter({ hasText: /^Chrome$/ })
        .click();
      await filter.click();
      await search.fill("筛选样本");
      await page.getByText("共 1 项", { exact: true }).waitFor();
      await records.getByText("筛选样本 URL", { exact: true }).waitFor();
      assert.equal(await records.count(), 1);

      await filter.click();
      await page.getByRole("combobox", { name: "内容类型" }).click();
      await page
        .locator(".ant-select-item-option-content")
        .filter({ hasText: /^富文本$/ })
        .click();
      await filter.click();
      await page.getByText("共 2 项", { exact: true }).waitFor();
      await records.getByText("筛选样本 HTML", { exact: true }).waitFor();
      await records.getByText("筛选样本 RTF", { exact: true }).waitFor();
      assert.equal(await records.count(), 2);
      await screenshot(page, "clipboard-text-filters.png");
    },
  );
});

test("a scrolled list anchors quick-paste hints in view and back-to-top returns to the top", async () => {
  await withPage("?mock=1", { height: 600, width: 360 }, async (page) => {
    await page
      .getByRole("listbox")
      .getByRole("option")
      .nth(5)
      .waitFor({ state: "attached" });

    const anchor = await page.evaluate(async () => {
      const scroller = document.querySelector("[data-virtuoso-scroller]");
      scroller.scrollTop = 900;
      await new Promise((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(resolve));
      });

      const viewport = scroller.getBoundingClientRect();
      const options = [
        ...document.querySelectorAll(
          '[data-testid="virtuoso-item-list"] [role="option"]',
        ),
      ];
      const intersects = (option) => {
        if (!option) return false;
        const rect = option.getBoundingClientRect();
        return rect.bottom > viewport.top + 1 && rect.top < viewport.bottom;
      };

      return {
        hintInView: intersects(
          options.find((option) => {
            return (
              option.querySelector("span.rounded-1")?.textContent?.trim() ===
              "1"
            );
          }),
        ),
        scrollTop: scroller.scrollTop,
        selectionInView: intersects(
          options.find((option) => {
            return option.getAttribute("aria-selected") === "true";
          }),
        ),
      };
    });

    assert.ok(anchor.scrollTop > 500, "list should have scrolled");
    assert.equal(anchor.hintInView, true);
    assert.equal(anchor.selectionInView, true);

    const backToTop = page.getByRole("button", { name: "回到顶部" });
    assert.match(await backToTop.getAttribute("class"), /opacity-100/);

    await backToTop.click();
    await page.waitForFunction(() => {
      return document.querySelector("[data-virtuoso-scroller]").scrollTop <= 1;
    });
    assert.match(await backToTop.getAttribute("class"), /opacity-0/);
  });
});

test("reopening a scrolled list refreshes around the same visible record", async () => {
  await withPage(
    "?mock=1&reopenAnchor=1",
    { height: 680, width: 360 },
    async (page) => {
      const readAnchor = () => {
        return page.evaluate(() => {
          const scroller = document.querySelector("[data-virtuoso-scroller]");
          const view = scroller.getBoundingClientRect();
          const pinned = scroller.querySelector(
            "[data-clipboard-sticky-items]",
          );
          const top = view.top + (pinned?.getBoundingClientRect().height ?? 0);
          const rows = scroller.querySelectorAll(
            '[data-testid="virtuoso-item-list"] [data-index]',
          );
          for (const row of rows) {
            const rect = row.getBoundingClientRect();
            if (rect.bottom > top + 1 && rect.top < view.bottom) {
              return {
                index: Number(row.getAttribute("data-index")),
                offset: rect.top - top,
                text: row.textContent,
              };
            }
          }
          return null;
        });
      };

      await page.getByRole("option").nth(4).waitFor();
      await page.evaluate(() => {
        window.__mockTauriEmit("window://visibility", {
          label: "clipboard",
          visible: true,
        });
        document.querySelector("[data-virtuoso-scroller]").scrollTop = 1100;
      });
      await page.waitForFunction(() => {
        const first = document.querySelector(
          '[data-testid="virtuoso-item-list"] [data-index]',
        );
        return Number(first?.getAttribute("data-index")) > 5;
      });
      const before = await readAnchor();
      assert.ok(before?.text);

      await page.evaluate(() => {
        window.__mockTauriEmit("window://visibility", {
          label: "clipboard",
          visible: false,
        });
        window.__mockPrependClipboardItems(90);
        window.__mockTauriEmit("clipboard://updated", { kind: "text" });
        window.__mockTauriEmit("window://visibility", {
          label: "clipboard",
          visible: true,
        });
      });
      await page.waitForFunction(() => {
        return window.__mockCommands.some(({ args, cmd }) => {
          return cmd === "list_clipboard_items" && args.anchorId;
        });
      });
      await page.waitForFunction((targetIndex) => {
        const anchor = document.querySelector(
          `[data-testid="virtuoso-item-list"] [data-index="${targetIndex}"]`,
        );
        const scroller = document
          .querySelector("[data-virtuoso-scroller]")
          .getBoundingClientRect();
        const rect = anchor?.getBoundingClientRect();
        return rect && rect.top < scroller.bottom && rect.bottom > scroller.top;
      }, before.index + 90);
      const after = await readAnchor();
      assert.equal(after.index, before.index + 90);
      assert.equal(after.text, before.text);
      assert.ok(
        Math.abs(after.offset - before.offset) <= 2,
        JSON.stringify({ after, before }),
      );
      await screenshot(page, "clipboard-reopen-anchor.png");
    },
  );
});

test("cloud OCR cancellation leaves the system engine active", async () => {
  await withPage(
    "?mock=1&win=preference&ocrConfigured=1#/preference",
    { height: 600, width: 960 },
    async (page) => {
      const selector = page
        .locator('[data-preference-setting-id="capture.ocr"]')
        .getByRole("combobox");
      await selector.click();
      await page
        .getByText("智谱识别", { exact: true })
        .filter({ visible: true })
        .click();
      const dialog = page.getByRole("dialog");
      await dialog.waitFor();
      const engineChanges = () =>
        page.evaluate(() => {
          return window.__mockCommands
            .filter((call) => {
              return (
                call.cmd === "update_settings" &&
                call.args?.patch?.clipboard?.capture?.ocrProvider
              );
            })
            .map((call) => {
              return call.args.patch.clipboard.capture.ocrProvider;
            });
        });
      assert.deepEqual(await engineChanges(), []);
      await page
        .locator(".ant-select-dropdown:visible")
        .waitFor({ state: "hidden" });
      await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "hidden" });
      assert.deepEqual(await engineChanges(), []);
      await selector.click();
      await page
        .getByText("智谱识别", { exact: true })
        .filter({ visible: true })
        .click();
      const enable = dialog.getByRole("button", { name: "启用云端识别" });
      await enable.click({ trial: true });
      await screenshot(page, "cloud-ocr.png");
      await enable.click();
      await dialog.waitFor({ state: "hidden" });
      assert.deepEqual(await engineChanges(), ["zhipu"]);
    },
  );
});

test("usage statistics show daily captures as an accessible line chart", async () => {
  for (const [theme, width] of [
    ["light", 960],
    ["dark", 640],
  ]) {
    await withPage(
      `?mock=1&win=preference&theme=${theme}#/preference`,
      { height: 700, width },
      async (page) => {
        await page.getByRole("button", { exact: true, name: "数据" }).click();
        await page
          .locator('[data-preference-setting-id="localData.usageStats"]')
          .getByRole("button")
          .click();
        const dialog = page.getByRole("dialog", { name: "使用统计" });
        const chart = dialog.getByRole("img", {
          exact: true,
          name: "每日采集趋势",
        });
        await chart.waitFor();

        const legend = dialog.getByRole("group", { name: "趋势图例" });
        assert.equal(await legend.getByRole("button").count(), 13);
        assert.equal(
          await legend
            .getByRole("button", { name: "总采集" })
            .getAttribute("aria-pressed"),
          "true",
        );
        assert.equal(
          await legend
            .getByRole("button", { name: "邮箱" })
            .getAttribute("aria-pressed"),
          "false",
          "无数据的分类默认不显示但仍保留在图例",
        );

        // 默认可见：总采集 + 文本 / 图片 / 链接三条分类线。
        assert.equal(
          await chart.locator("polyline:not(.trend-hit)").count(),
          4,
        );
        const point = dialog.getByRole("button", {
          name: "2026-10-20 · 总采集 5",
        });
        const first = await point.boundingBox();
        const last = await dialog
          .getByRole("button", { name: "2026-10-26 · 总采集 23" })
          .boundingBox();
        assert.ok(first && last && first.x < last.x && first.y > last.y);
        assert.ok(
          await dialog
            .getByRole("button", { name: "2026-10-20 · 文本 5" })
            .isVisible(),
        );
        assert.ok(
          await dialog
            .getByRole("button", { name: "2026-10-22 · 图片 4" })
            .isVisible(),
        );
        await point.focus();
        await page
          .getByRole("tooltip")
          .getByText("2026-10-20 · 总采集 5")
          .waitFor();

        // 图例只影响对应曲线。
        await legend.getByRole("button", { name: "文本" }).click();
        assert.equal(
          await chart.locator("polyline:not(.trend-hit)").count(),
          3,
        );
        assert.equal(
          await dialog
            .getByRole("button", { name: "2026-10-20 · 文本 5" })
            .count(),
          0,
        );
        await legend.getByRole("button", { name: "文本" }).click();
        assert.equal(
          await chart.locator("polyline:not(.trend-hit)").count(),
          4,
        );

        await dialog.getByText("近30天", { exact: true }).click();
        await dialog
          .getByRole("button", { name: "2026-10-30 · 总采集 92" })
          .waitFor();
        assert.equal(
          await dialog
            .getByRole("button", { name: /2026-10-.* · 总采集/ })
            .count(),
          30,
        );
        await screenshot(page, `usage-trend-30-days-${theme}-${width}.png`);
        await dialog.getByText("近7天", { exact: true }).click();
        await dialog
          .getByRole("button", { name: "2026-10-26 · 总采集 23" })
          .waitFor();
        await screenshot(page, `usage-trend-${theme}-${width}.png`);
      },
    );
  }
});

test("usage statistics keep zero totals, translate labels and explain missing category data", async () => {
  await withPage(
    "?mock=1&win=preference&lang=en-US&emptyUsageStats=1#/preference",
    { height: 700, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "Data" }).click();
      await page
        .locator('[data-preference-setting-id="localData.usageStats"]')
        .getByRole("button")
        .click();
      const dialog = page.getByRole("dialog", { name: "Usage Statistics" });
      const chart = dialog.getByRole("img", {
        exact: true,
        name: "Daily captures",
      });
      await chart.waitFor();
      assert.equal(await chart.locator("polyline:not(.trend-hit)").count(), 1);
      assert.equal(
        await dialog
          .getByRole("button", { name: /2026-10-.* · Total captures 0/ })
          .count(),
        7,
      );
      await dialog.getByText(/No category data yet/).waitFor();
      await dialog
        .getByRole("button", { name: "2026-10-20 · Total captures 0" })
        .focus();
      await page
        .getByRole("tooltip")
        .getByText("2026-10-20 · Total captures 0")
        .waitFor();
      await screenshot(page, "usage-trend-empty-en.png");
    },
  );
});

test("category lines break on gap days and mark the first day partial", async () => {
  await withPage(
    "?mock=1&win=preference&categoryGaps=1#/preference",
    { height: 700, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "数据" }).click();
      await page
        .locator('[data-preference-setting-id="localData.usageStats"]')
        .getByRole("button")
        .click();
      const dialog = page.getByRole("dialog", { name: "使用统计" });
      await dialog
        .getByRole("img", { exact: true, name: "每日采集趋势" })
        .waitFor();

      await dialog.getByText(/分类统计从 2026-10-20 开始/).waitFor();
      await dialog.getByText(/统计可能不完整/).waitFor();

      // 缺口日（10-22）没有数据点，前后日期仍在：线断开而不是画成零。
      assert.equal(
        await dialog
          .getByRole("button", { name: /2026-10-22 · (总采集|文本|图片|链接)/ })
          .count(),
        0,
      );
      assert.ok(
        await dialog
          .getByRole("button", { name: "2026-10-21 · 总采集 8" })
          .isVisible(),
      );
      assert.ok(
        await dialog
          .getByRole("button", { name: "2026-10-23 · 总采集 14" })
          .isVisible(),
      );
      assert.equal(
        await dialog.getByRole("button", { name: /2026-10-.* · 文本/ }).count(),
        6,
        "文本线在缺口日断开后剩 6 个点",
      );
      await screenshot(page, "usage-trend-gap.png");
    },
  );
});

test("disabled statistics explains that no new records are added", async () => {
  await withPage(
    "?mock=1&win=preference&lang=en-US#/preference",
    { height: 700, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "Data" }).click();
      await page
        .locator('[data-preference-setting-id="localData.usageStats"]')
        .getByRole("button")
        .click();
      const dialog = page.getByRole("dialog", { name: "Usage Statistics" });
      await dialog
        .getByRole("img", { exact: true, name: "Daily captures" })
        .waitFor();
      assert.equal(await dialog.getByText(/off; no new records/).count(), 0);

      await page.evaluate(() => {
        return window.__TAURI_INTERNALS__.invoke("update_settings", {
          patch: { clipboard: { stats: { enabled: false } } },
        });
      });
      await dialog.getByText(/Capture statistics are off/).waitFor();
      await screenshot(page, "usage-trend-disabled.png");
    },
  );
});

test("source app icons appear in the filter, selected chip and usage statistics", async () => {
  await withPage(
    "?mock=1&appIcons=1",
    { height: 700, width: 420 },
    async (page) => {
      const cdp = await page.context().newCDPSession(page);
      await cdp.send("Runtime.enable");
      assert.equal(
        (
          await cdp.send("Runtime.evaluate", {
            expression: "document.visibilityState",
          })
        ).result.value,
        "visible",
      );
      await page.getByRole("button", { name: "筛选" }).click();
      await page.getByRole("combobox", { name: "来源应用" }).click();
      await page.waitForFunction(() => {
        return window.__mockCommands.some(({ cmd, args }) => {
          return cmd === "list_all_apps" && args?.groupPackageVersions === true;
        });
      });
      const option = page
        .locator(".ant-select-item-option-content")
        .filter({ hasText: "Chrome" });
      await option.locator('img[src="/logo.png"]').waitFor();
      await option.click();
      // antd v6 已选值渲染在 `.ant-select-content-has-value`（无 selection-item）。
      await page
        .locator(".ant-select-content-has-value")
        .filter({ hasText: "Chrome" })
        .locator('img[src="/logo.png"]')
        .waitFor();
      await page
        .locator(".ant-tag")
        .filter({ hasText: "Chrome" })
        .locator('img[src="/logo.png"]')
        .waitFor();
      await cdp.detach();
    },
  );

  // 无缓存图标与图标文件加载失败都回退通用应用图标，不留破图。
  for (const flag of ["", "&appIconBroken=1"]) {
    await withPage(
      `?mock=1${flag}`,
      { height: 700, width: 420 },
      async (page) => {
        await page.getByRole("button", { name: "筛选" }).click();
        await page.getByRole("combobox", { name: "来源应用" }).click();
        const option = page
          .locator(".ant-select-item-option-content")
          .filter({ hasText: "Chrome" });
        await option.locator("i.i-lucide\\:app-window").waitFor({
          timeout: 10_000,
        });
        assert.equal(await option.locator("img").count(), 0);
      },
    );
  }

  await withPage(
    "?mock=1&appIcons=1&win=preference#/preference",
    { height: 700, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "数据" }).click();
      await page
        .locator('[data-preference-setting-id="localData.usageStats"]')
        .getByRole("button")
        .click();
      const dialog = page.getByRole("dialog", { name: "使用统计" });
      const source = dialog.getByText("Chrome", { exact: true }).locator("..");
      await source.locator('img[src="/logo.png"]').waitFor();
    },
  );
});

test("storage chart shows each type and follows the selected scope", async () => {
  for (const [theme, width] of [
    ["light", 960],
    ["dark", 640],
  ]) {
    await withPage(
      `?mock=1&win=preference&theme=${theme}#/preference`,
      { height: 700, width },
      async (page) => {
        await page.getByRole("button", { exact: true, name: "数据" }).click();
        await page.getByRole("row", { name: /图片.*4/ }).waitFor();

        const chart = page.getByRole("list", { name: "内容类型分布" });
        assert.equal(await chart.count(), 1);
        assert.equal(await chart.getByRole("img").count(), 12);

        const image = chart.getByRole("img", { name: /^图片,/ });
        const text = chart.getByRole("img", { name: /^文本,/ });
        assert.match(await image.getAttribute("title"), /数量:\s*4/);
        assert.match(await image.getAttribute("title"), /大小:\s*1\.9 MB/);
        assert.match(
          await chart
            .getByRole("listitem")
            .filter({ hasText: "图片" })
            .getAttribute("title"),
          /数量:\s*4/,
        );
        assert.match(await text.getAttribute("title"), /数量:\s*20/);
        assert.match(await text.getAttribute("title"), /大小:\s*49 KB/);
        assert.ok(
          (await image.boundingBox()).height >
            (await text.boundingBox()).height,
        );

        await screenshot(page, `storage-chart-${theme}-${width}.png`);
        await page.getByText("仅收藏", { exact: true }).click();
        await page.getByRole("row", { name: /文本.*\b2\b/ }).waitFor();
        assert.match(await text.getAttribute("title"), /数量:\s*2/);
        assert.match(await text.getAttribute("title"), /大小:\s*4\.9 KB/);
        assert.match(await image.getAttribute("title"), /数量:\s*0/);
      },
    );
  }
});

test("storage chart translates its labels and values", async () => {
  await withPage(
    "?mock=1&win=preference&lang=en-US#/preference",
    { height: 700, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "Data" }).click();
      await page.getByRole("row", { name: /Image.*4/ }).waitFor();

      const chart = page.getByRole("list", {
        name: "Content type distribution",
      });
      const image = chart.getByRole("img", { name: /^Image,/ });
      assert.equal(await chart.getByRole("img").count(), 12);
      assert.match(await image.getAttribute("title"), /Count:\s*4/);
      assert.match(await image.getAttribute("title"), /Size:\s*1\.9 MB/);
    },
  );
});

test("empty storage keeps the chart visible with zero values", async () => {
  await withPage(
    "?mock=1&win=preference&emptyStorage=1#/preference",
    { height: 700, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "数据" }).click();
      await page.getByText("没有符合条件的记录", { exact: true }).waitFor();

      const chart = page.getByRole("list", { name: "内容类型分布" });
      assert.equal(await chart.getByRole("img").count(), 12);
      const image = chart.getByRole("img", { name: /^图片,/ });
      assert.match(await image.getAttribute("title"), /数量:\s*0/);
      assert.match(await image.getAttribute("title"), /大小:\s*0 B/);
      assert.ok(
        await page.getByRole("button", { name: /清理选中/ }).isDisabled(),
      );
      await screenshot(page, "storage-chart-empty.png");
    },
  );
});

test("a failed storage filter clears its selection and can retry", async () => {
  await withPage(
    "?mock=1&win=preference&theme=dark#/preference",
    { height: 600, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "数据" }).click();
      const row = page.getByRole("row", { name: /文本.*20/ });
      await row.getByRole("checkbox").check();
      await page.evaluate(() => {
        window.__mockFailNext.get_storage_type_stats = 1;
      });
      await page.getByText("仅收藏", { exact: true }).click();
      await page.getByText("无法加载存储统计", { exact: true }).waitFor();
      assert.equal(await row.count(), 0);
      assert.equal(
        await page.getByRole("list", { name: "内容类型分布" }).count(),
        0,
      );
      assert.equal(await page.locator(".ant-message-error").count(), 0);
      assert.ok(
        await page.getByRole("button", { name: /清理选中/ }).isDisabled(),
      );
      await screenshot(page, "storage-filter-error.png");
      await page.getByRole("button", { name: /^重\s*试$/ }).click();
      await page.getByRole("row", { name: /文本.*\b2\b/ }).waitFor();
      assert.equal(await row.count(), 0);
      assert.ok(
        await page.getByRole("button", { name: /清理选中/ }).isDisabled(),
      );
      await page.getByText("全部", { exact: true }).first().click();
      await row.waitFor();
      await page.getByRole("list", { name: "内容类型分布" }).waitFor();
      await page.getByRole("row", { name: /RTF/ }).waitFor();
      await screenshot(page, "storage-dashboard.png");
    },
  );
});

test("editing and hiding a group preserves its retention policy", async () => {
  await withPage(
    "?mock=1&layout=sideNav",
    { height: 600, width: 360 },
    async (page) => {
      const group = page.getByRole("button", { exact: true, name: "工作" });
      const edit = async () => {
        await group.click({ button: "right" });
        await page.getByRole("menuitem", { name: "编辑分组" }).click();
        return page.getByRole("dialog", { name: "编辑分组" });
      };
      const dialog = await edit();
      const retention = dialog.getByRole("spinbutton", { name: "保留天数" });
      await retention.fill("7");
      await dialog.getByRole("button", { name: /^保\s*存$/ }).click();
      await dialog.waitFor({ state: "hidden" });

      await edit();
      assert.equal(await retention.inputValue(), "7");
      if (process.env.ECO_UI_SCREENSHOTS) {
        await page.locator(".ant-message-success").waitFor({ state: "hidden" });
        await dialog
          .getByRole("button", { name: /^保\s*存$/ })
          .click({ trial: true });
        await screenshot(page, "clipboard-group-retention.png");
      }
      await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "hidden" });
      await group.click({ button: "right" });
      await page.getByRole("menuitem", { name: "隐藏分组" }).click();
      await group.waitFor({ state: "hidden" });

      const updates = await page.evaluate(() => {
        return window.__mockCommands
          .filter((call) => {
            return call.cmd === "update_clipboard_group";
          })
          .map((call) => {
            return call.args.input;
          });
      });
      assert.deepEqual(
        updates.map((input) => [input.retentionDays, input.isHidden]),
        [
          [7, false],
          [7, true],
        ],
      );
    },
  );
});

test("onboarding shows a usable shortcut and explains platform permissions", async () => {
  await withPage(
    "?mock=1&win=onboarding#/onboarding",
    { height: 600, width: 900 },
    async (page) => {
      await page
        .getByRole("textbox", { name: "试着找回刚复制的文字" })
        .waitFor();
      await page.getByRole("button", { name: "打开历史" }).click();
      const opensHistory = await page.evaluate(() => {
        return window.__mockCommands.some((call) => {
          return call.cmd === "show_window" && call.args.label === "clipboard";
        });
      });
      assert.ok(opensHistory);
      await screenshot(page, "onboarding.png");
      await page.getByRole("button", { name: "开始设置" }).click();
      await page.getByRole("heading", { name: "可选的管理员权限" }).waitFor();
    },
  );
  await withPage(
    "?mock=1&win=onboarding&platform=macos&lang=en-US#/onboarding",
    { height: 600, width: 900 },
    async (page) => {
      await page.getByRole("button", { name: "Start setup" }).click();
      await page.getByText(/Accessibility lets EcoPasteSuper paste/).waitFor();
      await page
        .getByText(/only needed to read protected file locations/)
        .waitFor();
      await page.getByRole("button", { name: "Next" }).click();
      await page.getByRole("heading", { name: "Set Shortcuts" }).waitFor();
    },
  );
});

test("onboarding shows migration only when legacy data was found", async () => {
  for (const found of [false, true]) {
    const legacy = found ? "&legacyData=1" : "";
    await withPage(
      `?mock=1&win=onboarding&lang=en-US${legacy}#/onboarding`,
      { height: 600, width: 900 },
      async (page) => {
        await page.getByRole("button", { name: "Start setup" }).click();
        const next = page.getByRole("button", { exact: true, name: "Next" });
        for (const heading of [
          "Optional administrator access",
          "Set Shortcuts",
          "Set Ignored Apps",
        ]) {
          await page
            .getByRole("heading", { exact: true, name: heading })
            .waitFor();
          await next.click();
        }
        if (found) {
          await page
            .getByRole("heading", { exact: true, name: "Legacy Data" })
            .waitFor();
          await page
            .getByRole("checkbox", { name: "Favorite items" })
            .waitFor();
          await page.getByRole("button", { exact: true, name: "Skip" }).click();
        }
        await page
          .getByRole("heading", { name: "Start Using EcoPasteSuper" })
          .waitFor();

        const steps = await page.evaluate(() => {
          return window.__mockCommands
            .filter((call) => {
              return call.cmd === "set_onboarding_step";
            })
            .map((call) => {
              return call.args.step;
            });
        });
        assert.deepEqual(steps, found ? [1, 2, 3, 4, 5] : [1, 2, 3, 5]);
      },
    );
  }
});

test("a configured but occupied shortcut is labeled inactive", async () => {
  await withPage(
    "?mock=1&win=preference&shortcutConflict=1#/preference",
    { height: 600, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "快捷键" }).click();
      await page
        .getByRole("alert")
        .getByText(/此快捷键未生效/)
        .waitFor();
      await page.evaluate(() => {
        window.__mockTauriEmit("shortcut://status", []);
      });
      await page.getByText(/此快捷键未生效/).waitFor({ state: "hidden" });
    },
  );
});

test("cloud sync has a direct setup entry and is searchable as WebDAV", async () => {
  await withPage("?mock=1", { height: 600, width: 360 }, async (page) => {
    await page.getByRole("button", { name: /未配置云端同步/ }).click();
    assert.ok(
      await page.evaluate(() => {
        return window.__mockCommands.some((call) => {
          return (
            call.cmd === "open_preference_with_highlight" &&
            call.args.settingId === "backup.s3Cloud"
          );
        });
      }),
    );
  });

  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 600, width: 960 },
    async (page) => {
      await page.getByRole("textbox", { name: "搜索配置项" }).fill("WebDAV");
      await page.getByRole("button", { name: /云端备份.*WebDAV/ }).click();
      await page.getByRole("heading", { exact: true, name: "数据" }).waitFor();
      await page
        .locator('[data-preference-setting-id="backup.s3Cloud"]')
        .getByRole("button")
        .click();
      await page
        .getByRole("dialog")
        .getByText(/WebDAV/)
        .first()
        .waitFor();
    },
  );
});

test("the optional plain paste shortcut can be recorded and reports conflicts", async () => {
  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 600, width: 960 },
    async (page) => {
      await page.getByRole("button", { exact: true, name: "快捷键" }).click();
      const row = page.locator(
        '[data-preference-setting-id="shortcuts.pastePlain"]',
      );
      await row.getByText("全局纯文本粘贴", { exact: true }).waitFor();
      await row.getByText("点击录制快捷键", { exact: true }).waitFor();
      await row.locator("input").click();
      await page.keyboard.press("ControlOrMeta+V");
      await page.getByText(/已被「系统粘贴」占用/).waitFor();
      await page.keyboard.press("Alt+C");
      await page.getByText(/已被「打开剪贴板窗口」占用/).waitFor();
      await page.keyboard.press("Control+Shift+U");
      await page.waitForFunction(() => {
        return window.__mockCommands.some((call) => {
          return (
            call.cmd === "update_settings" &&
            call.args.patch.shortcuts?.pastePlain === "Control+Shift+U"
          );
        });
      });
      await page.evaluate(() => {
        window.__mockTauriEmit("shortcut://status", [
          {
            action: "paste_plain",
            binding: "Control+Shift+U",
            reason: "mock: occupied",
          },
        ]);
      });
      await row.getByRole("alert").waitFor();

      await row.locator("fieldset").hover();
      await row.getByRole("button", { name: "清除快捷键" }).click();
      await page.waitForFunction(() => {
        return window.__mockCommands.some((call) => {
          return (
            call.cmd === "update_settings" &&
            call.args.patch.shortcuts?.pastePlain === ""
          );
        });
      });
      await row.getByRole("alert").waitFor({ state: "hidden" });
      await row.getByText("点击录制快捷键", { exact: true }).waitFor();
    },
  );
});

test("a mixed batch deletion offers exact undo and direct recycle access", async () => {
  await withPage("?mock=1", { height: 780, width: 360 }, async (page) => {
    const list = page.getByRole("listbox");
    const text = list.getByRole("option").filter({ hasText: "测试记录 1 号" });
    const image = list.getByRole("option").filter({
      has: page.getByText("4小时前", { exact: true }),
    });
    await text.waitFor();
    await page.evaluate(() => {
      window.__mockTauriEmit("window://visibility", {
        label: "clipboard",
        visible: true,
      });
    });
    await text.click({ modifiers: ["Control"] });
    await image.click();
    const batch = page.getByRole("region", { name: "批量操作" });
    await batch.getByRole("button", { exact: true, name: "删除" }).click();
    const confirm = page.getByRole("dialog", { name: "批量删除记录" });
    await confirm.getByText(/普通记录移入回收站/).waitFor();
    await confirm.getByRole("button", { name: /^删\s*除$/ }).click();
    await text.waitFor({ state: "hidden" });
    await image.waitFor({ state: "hidden" });
    await page.getByRole("button", { name: "撤销删除" }).click();
    await text.waitFor();
    await image.waitFor();
    const command = await page.evaluate(() => {
      return window.__mockCommands.find((call) => {
        return call.cmd === "undo_clipboard_delete";
      });
    });
    assert.equal(command.args.recoveryId, "recovery-1");

    await page.getByRole("button", { name: "更多操作" }).click();
    await page.getByRole("menuitem", { name: "回收站" }).click();
    const recycleBin = page.getByRole("dialog", { name: "回收站" });
    const restore = recycleBin.getByRole("button", { name: "恢复" }).first();
    const bounds = await restore.boundingBox();
    assert.ok(bounds && bounds.x >= 0 && bounds.x + bounds.width <= 360);
    await restore.click({ trial: true });
    await screenshot(page, "clipboard-recycle-bin.png");
  });
});

test("a record can save, display and clear expiry while protected items explain the limit", async () => {
  await withPage("?mock=1", { height: 680, width: 360 }, async (page) => {
    const list = page.getByRole("listbox");
    const target = list
      .getByRole("option")
      .filter({ hasText: "测试记录 1 号" });

    const openExpiry = async (item) => {
      await item.click({ button: "right" });
      await page.evaluate(() => {
        const menu = window.__mockCommands.findLast((call) => {
          return call.cmd === "popup_clipboard_item_menu";
        });
        const { availableActions, itemId } = menu.args.input;
        if (!availableActions.includes("editExpiry")) {
          throw new Error("The item menu does not include expiration");
        }
        window.__mockTauriEmit("clipboard://menu-action", {
          action: "editExpiry",
          itemId,
        });
      });
      const dialog = page.getByRole("dialog", { name: "记录到期设置" });
      await dialog.waitFor();
      return dialog;
    };

    let dialog = await openExpiry(target);
    await dialog.getByRole("button", { name: "一小时后" }).click();
    await dialog.getByRole("button", { name: /^保\s*存$/ }).click();
    await target.getByText(/到期/).waitFor();
    dialog = await openExpiry(target);
    const clearExpiry = dialog.getByRole("button", { name: "取消到期" });
    await clearExpiry.click({ trial: true });
    await screenshot(page, "clipboard-expiry.png");
    await clearExpiry.click();
    await target.getByText(/到期/).waitFor({ state: "hidden" });

    const pinned = list
      .getByRole("option")
      .filter({ hasText: "测试记录 2 号" });
    dialog = await openExpiry(pinned);
    await dialog.getByText(/收藏和置顶记录受到保护/).waitFor();
    assert.ok(
      await dialog.getByRole("button", { name: /^保\s*存$/ }).isDisabled(),
    );
    const deadlines = await page.evaluate(() => {
      return window.__mockCommands
        .filter((call) => {
          return call.cmd === "set_clipboard_item_expiry";
        })
        .map((call) => {
          return call.args.expiresAt;
        });
    });
    assert.match(deadlines[0], /Z$/);
    assert.equal(deadlines[1], null);
  });
});

test("full text can be viewed, copied in part, and edited without losing the tail", async () => {
  await withPage(
    "?mock=1&longTextEdit=1",
    { height: 700, width: 680 },
    async (page) => {
      const row = page.getByRole("option");
      const viewText = row.getByRole("button", { name: "查看全文" });
      await row.waitFor();
      assert.equal(await viewText.count(), 0);
      await row.hover();
      await viewText.waitFor();
      await page.getByRole("textbox", { name: "搜索剪贴板..." }).hover();
      await viewText.waitFor({ state: "hidden" });
      await row.hover();
      await viewText.click();
      const dialog = page.getByRole("dialog", { name: "查看全文" });
      const input = dialog.getByRole("textbox");
      await input.waitFor();
      const original = await input.inputValue();
      assert.ok(original.length > 256);
      assert.ok(original.endsWith("\n  长文本末尾  \n"));
      assert.equal(await input.getAttribute("readonly"), "");

      await input.click();
      const selectedText = "  长文本末尾  ";
      await input.evaluate((element, text) => {
        const start = element.value.lastIndexOf(text);
        element.setSelectionRange(start, start + text.length);
      }, selectedText);
      await dialog.getByRole("button", { name: "复制选中" }).click();
      assert.equal(
        await page.evaluate(() => {
          return window.__mockCommands.findLast(
            (call) => call.cmd === "write_text_to_clipboard",
          )?.args.text;
        }),
        selectedText,
      );
      await page.evaluate(() => {
        window.__mockTauriEmit("demo://mask", true);
      });
      await dialog.getByText("演示遮挡已开启").waitFor();
      assert.equal(await input.count(), 0);
      await page.evaluate(() => {
        window.__mockTauriEmit("demo://mask", false);
      });
      await dialog.getByRole("button", { name: /^取\s*消$/ }).click();

      await page.evaluate(() => {
        window.__mockTauriEmit("clipboard://menu-action", {
          action: "editContent",
          itemId: "long-text-edit",
        });
      });
      const editor = page.getByRole("dialog", { name: "编辑内容" });
      const draft = editor.getByRole("textbox");
      assert.equal(await draft.inputValue(), original);
      const save = editor.getByRole("button", { name: /^保\s*存$/ });
      assert.ok(await save.isDisabled());
      const updated = original.replace("长文本第一行", "已更新开头");
      await draft.fill(updated);
      await save.click();
      await editor.waitFor({ state: "hidden" });
      assert.equal(
        await page.evaluate(() => {
          return window.__mockCommands.findLast(
            (call) => call.cmd === "update_clipboard_item_content",
          )?.args.content;
        }),
        updated,
      );
    },
  );
});

test("preference navigation reaches the last tab in a short viewport", async () => {
  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 320, width: 600 },
    async (page) => {
      const nav = page.locator("aside nav");
      const about = nav.getByRole("button", { name: "关于" });
      await about.waitFor();
      assert.ok(
        await nav.evaluate(
          (element) => element.scrollHeight > element.clientHeight,
        ),
      );
      await about.click();
      assert.equal(await about.getAttribute("aria-current"), "page");
    },
  );
});

test("manual favorite sorting is translated and searchable in both languages", async () => {
  const locales = [
    {
      description: "开启后收藏分组内可拖拽卡片调整顺序。",
      language: "zh-CN",
      search: "搜索配置项",
      title: "收藏手动排序",
    },
    {
      description: "Drag cards in the favorite group to reorder them.",
      language: "en-US",
      search: "Search settings",
      title: "Manual favorite sorting",
    },
  ];

  for (const locale of locales) {
    await withPage(
      `?mock=1&win=preference&lang=${locale.language}#/preference`,
      { height: 680, width: 960 },
      async (page) => {
        await page
          .getByRole("textbox", { name: locale.search })
          .fill(locale.title);
        await page
          .getByRole("button", { name: new RegExp(locale.title) })
          .click();

        const row = page.locator(
          '[data-preference-setting-id="reuse.favoriteManualSort"]',
        );
        await row.getByText(locale.title, { exact: true }).waitFor();
        await row.getByText(locale.description, { exact: true }).waitFor();
        await row.getByRole("switch").waitFor();
      },
    );
  }
});

test("reduce motion can be enabled locally and still follows the system when off", async () => {
  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 600, width: 960 },
    async (page) => {
      await page.emulateMedia({ reducedMotion: "no-preference" });
      await page
        .locator("aside nav")
        .getByRole("button", { name: "界面" })
        .click();
      await page.getByRole("button", { name: "外观与语言" }).click();
      const toggle = page
        .locator('[data-preference-setting-id="appearance.reduceMotion"]')
        .getByRole("switch");
      await toggle.waitFor();
      assert.equal(await toggle.getAttribute("aria-checked"), "false");
      await toggle.click();
      await page.waitForFunction(() =>
        document.documentElement.classList.contains("reduce-motion"),
      );

      await page.emulateMedia({ reducedMotion: "reduce" });
      await toggle.click();
      await page.waitForFunction(() => {
        return window.__mockCommands.some(
          ({ cmd, args }) =>
            cmd === "update_settings" &&
            args.patch.appearance?.reduceMotion === false,
        );
      });
      assert.equal(await page.locator("html.reduce-motion").count(), 1);
      await page.emulateMedia({ reducedMotion: "no-preference" });
      await page.waitForFunction(
        () => !document.documentElement.classList.contains("reduce-motion"),
      );
    },
  );
});

test("file capture saves extension and whole-megabyte limits separately", async () => {
  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 680, width: 960 },
    async (page) => {
      const size = page
        .locator('[data-preference-setting-id="capture.maxFileMb"]')
        .getByRole("spinbutton");
      const exceptions = page.getByRole("textbox", {
        name: "不收录的文件扩展名",
      });
      await size.fill("12");
      await exceptions.fill(".PDF\ntar.gz\n");
      await exceptions.blur();
      await page.waitForFunction(() => {
        const patches = window.__mockCommands
          .filter(({ cmd }) => cmd === "update_settings")
          .map(({ args }) => args.patch.clipboard?.capture);
        return (
          patches.some((setting) => setting?.maxFileMb === 12) &&
          patches.some(
            (setting) =>
              setting?.excludedFileExtensions?.join("|") === ".PDF|tar.gz",
          )
        );
      });
    },
  );
});

test("about copies app and platform diagnostics and allows retry", async () => {
  await withPage(
    "?mock=1&win=preference#/preference",
    { height: 600, width: 960 },
    async (page) => {
      await page
        .locator("aside nav")
        .getByRole("button", { name: "关于" })
        .click();
      const copy = page.getByRole("button", { name: "复制诊断信息" });
      await page.evaluate(() => {
        window.__mockFailNext.write_text_to_clipboard = 1;
      });
      await copy.click();
      await page.getByText("无法复制诊断信息", { exact: true }).waitFor();
      await copy.click();
      await page.getByText("诊断信息已复制", { exact: true }).waitFor();
      const text = await page.evaluate(() => {
        return window.__mockCommands.findLast(
          ({ cmd }) => cmd === "write_text_to_clipboard",
        )?.args.text;
      });
      assert.equal(
        text,
        "应用：EcoPasteSuper 1.2.0\n系统：Windows 10\n应用架构：x86_64",
      );
    },
  );
});

test("merge copy offers optional cleanup and keeps selected history on failure", async () => {
  await withPage("?mock=1", { height: 600, width: 360 }, async (page) => {
    const cards = page.getByRole("listbox").getByRole("option");
    await cards.nth(1).waitFor();
    const firstRecord = await cards.nth(0).textContent();
    const secondRecord = await cards.nth(1).textContent();
    await cards.nth(0).click({ modifiers: ["Control"] });
    await cards.nth(1).click();
    const actions = page.getByRole("region", { name: "批量操作" });
    const dialog = page.getByRole("dialog", { name: "合并复制" });
    const openMerge = async () => {
      await actions.getByRole("button", { name: "更多" }).click();
      await page.getByRole("menuitem", { name: "合并复制" }).click();
      await dialog.waitFor();
    };

    await openMerge();
    const choices = ["去除首尾空白", "去除空行", "去除重复行", "格式化 JSON"];
    for (const name of choices) {
      const checkbox = dialog.getByRole("checkbox", { name });
      assert.equal(await checkbox.isChecked(), false);
    }
    assert.ok(
      await dialog.getByRole("radio", { name: "保持原样" }).isChecked(),
    );
    await dialog.getByRole("checkbox", { name: choices[0] }).check();
    await page.waitForFunction(() => {
      return window.__mockCommands.some((call) => {
        return call.cmd === "set_clipboard_window_editing" && call.args.editing;
      });
    });
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "hidden" });
    await actions.getByText("已选 2 项").waitFor();
    await page.waitForFunction(() => {
      const focus = window.__mockCommands.findLast((call) => {
        return call.cmd === "set_clipboard_window_editing";
      });
      return focus?.args.editing === false;
    });

    await openMerge();
    for (const name of choices) {
      const checkbox = dialog.getByRole("checkbox", { name });
      assert.equal(await checkbox.isChecked(), false);
      await checkbox.check();
    }
    await dialog.getByRole("radio", { name: "转为小写" }).check();
    await dialog.getByRole("radio", { name: "转为大写" }).check();
    await screenshot(page, "clipboard-merge-copy.png");

    await page.evaluate(() => {
      window.__mockFailNext.merge_clipboard_items_to_text = 1;
    });
    const confirm = dialog.getByRole("button", { name: "合并复制" });
    await confirm.click();
    await page
      .getByText(/Mock failure: merge_clipboard_items_to_text/)
      .waitFor();
    assert.ok(
      await dialog.getByRole("checkbox", { name: choices[0] }).isChecked(),
    );
    await confirm.click();
    await dialog.waitFor({ state: "hidden" });
    await actions.waitFor({ state: "hidden" });
    await page.getByText("JSON 格式化失败，已复制未格式化的合并结果").waitFor();

    const mergeCalls = await page.evaluate(() => {
      return window.__mockCommands.filter((call) => {
        return call.cmd === "merge_clipboard_items_to_text";
      });
    });
    assert.equal(mergeCalls.length, 2);
    const result = mergeCalls.at(-1).args.input;
    assert.deepEqual(result.ids, ["item-0", "item-1"]);
    assert.deepEqual(result.cleanup, {
      case: "upper",
      dedupLines: true,
      dropBlankLines: true,
      formatJson: true,
      trim: true,
    });
    assert.equal(await cards.nth(0).textContent(), firstRecord);
    assert.equal(await cards.nth(1).textContent(), secondRecord);

    await cards.nth(0).click({ modifiers: ["Control"] });
    await cards.nth(1).click();
    await openMerge();
    await confirm.click();
    await page.getByText("已合并 2 条（跳过 0 条），结果已复制").waitFor();
    const defaultCleanup = await page.evaluate(() => {
      const copy = window.__mockCommands.findLast((call) => {
        return call.cmd === "merge_clipboard_items_to_text";
      });
      return copy.args.input.cleanup;
    });
    assert.deepEqual(defaultCleanup, {
      case: null,
      dedupLines: false,
      dropBlankLines: false,
      formatJson: false,
      trim: false,
    });
  });
});
