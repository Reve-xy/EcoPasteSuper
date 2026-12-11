/**
 * 内联 Tauri mock(非模块):由 vite 插件注入到 <body> 最前,在任何 ES 模块
 * 加载之前同步执行。仅当 URL 含 ?mock=1 时激活。
 * 设置快照由 Vite 从类型检查过的 settings.ts 注入。
 * 测试注入:window.__mockTauriEmit(event, payload) 可模拟任意 Rust → 前端事件。
 */
/* eslint-disable */
window.__mockErrors = [];
window.addEventListener("error", (e) => {
  window.__mockErrors.push(
    `ERROR: ${e.message} @${e.filename || "?"}:${e.lineno}`,
  );
});
window.addEventListener("unhandledrejection", (e) => {
  window.__mockErrors.push(
    `REJECT: ${e.reason && e.reason.message ? e.reason.message : String(e.reason)}`,
  );
});

(() => {
  var options = new URLSearchParams(location.search);
  if (options.get("mock") !== "1") return;
  var platform = options.get("platform") === "macos" ? "macos" : "windows";
  var isMac = platform === "macos";
  window.__mockCommands = [];
  window.__mockFailNext = {};
  if (options.has("failList")) window.__mockFailNext.list_clipboard_items = 1;

  // ?win=preference 等可模拟其它窗口(默认 clipboard),供偏好页等路由的 mock 验证。
  var winLabel = options.get("win") || "clipboard";

  var mockItems = [];
  for (var i = 0; i < 30; i++) {
    var isUrl = i % 9 === 4;
    var kind = i % 7 === 3 ? "image" : i % 11 === 5 ? "files" : "text";
    mockItems.push({
      availableActions: isUrl
        ? [
            "paste",
            "copy",
            "openLink",
            "cleanLink",
            "editNote",
            "editExpiry",
            "toggleFavorite",
            "togglePinned",
            "delete",
          ]
        : ["copy", "editExpiry"],
      codeLanguage: null,
      colorPreview: null,
      content: isUrl
        ? `https://example.com/page-${i}?utm_source=x&utm_campaign=launch&id=${i}`
        : i % 7 === 3
          ? `img${i}.png`
          : `测试记录 ${i} 号`,
      contentHash: `h${i}`,
      createdAt: new Date(Date.now() - i * 3600000).toISOString(),
      displayCreatedAt: `${i + 1}小时前`,
      fileEntries: null,
      filesPreviewKind: null,
      groupId: null,
      id: `item-${i}`,
      imageThumbnailPath: null,
      isFavorite: i % 20 === 0,
      isPinned: i % 10 === 2,
      isSensitive: false,
      kind: kind,
      matchSnippet: null,
      note: null,
      platform: "windows",
      searchText: isUrl
        ? `https://example.com/page-${i}`
        : `测试记录 ${i} 号`,
      size: 100 + i * 10,
      sourceAppIconPath: null,
      sourceAppId: null,
      sourceAppName: "测试应用",
      subKind: isUrl ? "url" : i % 13 === 0 ? "code" : null,
      summary: isUrl
        ? `https://example.com/page-${i}?utm_source=x&utm_campaign=launch&id=${i}`
        : `测试记录 ${i} 号——用于验证列表渲染、搜索、批量操作与统计功能`,
      updatedAt: new Date(Date.now() - i * 3600000).toISOString(),
      useCount: 1 + (i % 50),
    });
  }

  if (options.has("longTextEdit")) {
    const summary = "长文本第一行".repeat(43).slice(0, 256);
    const content = `  ${summary}\n  长文本末尾  \n`;
    mockItems = [{
      ...mockItems[1],
      availableActions: ["copy", "editContent"],
      id: "long-text-edit",
      content,
      searchText: content,
      summary,
    }];
  }

  if (options.has("textFilters")) {
    mockItems = [
      ["筛选样本 URL", "url", "g1", "app1"],
      ["筛选样本 HTML", "html", "g1", "app1"],
      ["筛选样本 RTF", "rtf", "g1", "app1"],
      ["筛选样本 普通文本", null, "g1", "app1"],
      ["筛选样本 其他应用", "url", "g1", null],
      ["筛选样本 其他分组", "rtf", null, "app1"],
      ["另一个关键词", "url", "g1", "app1"],
    ].map(([summary, subKind, groupId, sourceAppId], index) => {
      return {
        ...mockItems[index],
        content: summary,
        groupId,
        kind: "text",
        searchText: summary,
        sourceAppId,
        subKind,
        summary,
      };
    });
  }

  // 本轮新功能的 mock 状态:粘贴队列 / 演示遮挡 / 回收站 / 同步失败态。
  var demoMask = { enabled: false };
  var queue = [];
  var recycleRows = [];
  var deletedItems = new Map();
  var recoveryBatches = new Map();
  var recoverySequence = 0;
  for (var r = 0; r < 5; r++) {
    recycleRows.push({
      deletedAt: new Date(Date.now() - r * 7200000).toISOString(),
      id: `recycle-${r}`,
      kind: "text",
      size: 200 + r,
      subKind: null,
      summary: `已删除记录 ${r} 号`,
    });
  }
  var syncFail = new URLSearchParams(location.search).has("syncFail");

  var tauriListeners = new Map();
  window.__mockTauriListeners = tauriListeners;
  window.__mockTauriEmit = (event, payload) => {
    var list = tauriListeners.get(event) || [];
    list.forEach((cb) => cb({ event: event, id: 0, payload: payload }));
  };

  var queueSnapshot = () => ({
    current: queue[0] || null,
    entries: queue.slice(),
  });

  var cleanLinkMock = (url) => {
    try {
      var parsed = new URL(url);
      var removed = [];
      parsed.searchParams.forEach((_, key) => {
        if (
          key.indexOf("utm_") === 0 ||
          key === "gclid" ||
          key === "fbclid"
        ) {
          removed.push(key);
        }
      });
      removed.forEach((key) => parsed.searchParams.delete(key));
      return {
        cleanedUrl: parsed.toString(),
        removedParams: removed,
        skippedBySignature: false,
      };
    } catch (_e) {
      return { cleanedUrl: url, removedParams: [], skippedBySignature: false };
    }
  };

  var settings = window.__mockDefaultSettings;
  if (options.get("theme") === "dark") settings.appearance.theme = "dark";
  if (options.get("lang") === "en-US") settings.appearance.language = "en-US";
  var layout = options.get("layout");
  if (["classic", "sideNav", "right", "bottom"].includes(layout)) {
    settings.clipboard.display.layout = layout;
  }
  if (options.has("reopenAnchor")) {
    settings.clipboard.window.scrollToTopOnOpen = false;
    mockItems.sort((a, b) => Number(b.isPinned) - Number(a.isPinned));
    window.__mockPrependClipboardItems = (count) => {
      const firstUnpinned = mockItems.findIndex((item) => !item.isPinned);
      const template = mockItems.find((item) => item.kind === "text" && !item.isPinned);
      const rows = Array.from({ length: count }, (_, index) => ({
        ...template,
        id: `new-item-${index}`,
        summary: `新复制的记录 ${index}`,
      }));
      mockItems.splice(firstUnpinned, 0, ...rows);
    };
  }

  function publishSettings() {
    window.__mockTauriEmit("settings://updated", structuredClone(settings));
    return structuredClone(settings);
  }

  var groups = [
    {
      createdAt: "",
      icon: "i-lets-icons:folder",
      id: "g1",
      isHidden: false,
      name: "工作",
      retentionDays: null,
      sortOrder: 0,
      updatedAt: "",
    },
    {
      createdAt: "",
      icon: "i-lets-icons:box",
      id: "g2",
      isHidden: false,
      name: "生活",
      retentionDays: null,
      sortOrder: 1,
      updatedAt: "",
    },
  ];

  var handlers = {
    detect_legacy_data: () => {
      var found = options.has("legacyData");
      return {
        checkedAt: new Date().toISOString(),
        databaseFiles: [],
        found,
        importableItemCount: found ? 12 : 0,
        path: null,
        scanMessages: [],
      };
    },
    delete_clipboard_items: (a) => {
      var ids = new Set(a.ids || []);
      var removed = mockItems.filter((item) => ids.has(item.id) && !item.isFavorite && !item.isPinned);
      mockItems = mockItems.filter((item) => !removed.includes(item));
      var recoveryId = `recovery-${++recoverySequence}`;
      recoveryBatches.set(recoveryId, removed.map((item) => item.id));
      for (var item of removed) {
        deletedItems.set(item.id, item);
        recycleRows.unshift({
          deletedAt: new Date().toISOString(),
          id: item.id,
          kind: item.kind,
          size: item.size,
          subKind: item.subKind,
          summary: item.summary,
        });
      }
      return {
        failedCount: 0,
        missingCount: 0,
        recoveryId,
        remainingCount: 0,
        remainingIds: [],
        requestedCount: ids.size,
        skippedProtectedCount: ids.size - removed.length,
        status: "completed",
        succeededCount: removed.length,
      };
    },
    clean_clipboard_item_link: (a) => {
      var item = mockItems.find((it) => it.id === (a && a.id));
      return cleanLinkMock(item ? item.content : "");
    },
    clean_link_params: (a) =>
      cleanLinkMock((a && a.input && a.input.url) || ""),
    extend_paste_queue: (a) => {
      var ids = (a && a.input && a.input.ids) || [];
      ids.forEach((id) => {
        var item = mockItems.find((it) => it.id === id);
        if (item && !queue.some((e) => e.id === id)) {
          queue.push({
            id: id,
            kind: item.kind,
            plain: Boolean(a && a.plain),
            summary: item.summary,
          });
        }
      });
      window.__mockTauriEmit("paste-queue://updated", queueSnapshot());
      return queueSnapshot();
    },
    get_baidu_ocr_config: () => ({ configured: options.has("ocrConfigured") }),
    get_zhipu_ocr_config: () => ({ configured: options.has("ocrConfigured") }),
    get_global_shortcut_conflicts: () =>
      options.has("shortcutConflict")
        ? [{ action: "open_clipboard", binding: settings.shortcuts.openClipboard, reason: "mock: occupied" }]
        : [],
    get_clipboard_statistics: (a) => {
      const empty = options.has("emptyUsageStats");
      const length = a?.range?.type === "today" ? 1 : a?.range?.days === 30 ? 30 : 7;
      const startDay = a?.range?.type === "today" ? 26 : a?.range?.days === 30 ? 1 : 20;
      const dates = Array.from(
        { length },
        (_, i) => `2026-10-${String(startDay + i).padStart(2, "0")}`,
      );
      // 7 天窗口的分类计数（今天范围取最后一列；30 天窗口按公式展开）。
      const textAt = (i) => (length === 1 ? 6 : length === 30 ? ((i * 7) % 9) + 1 : [5, 3, 1, 8, 2, 4, 6][i]);
      const imageAt = (i) => (length === 1 ? 3 : length === 30 ? (i * 3) % 5 : [2, 4, 4, 0, 5, 2, 3][i]);
      const urlAt = (i) => (length === 1 ? 1 : length === 30 ? i % 3 : [0, 1, 2, 1, 0, 3, 1][i]);
      // categoryGaps：窗口第 3 天模拟统计写入缺口（分类与总量同时断线）。
      const gapIndex = options.has("categoryGaps") && length > 3 ? 2 : -1;

      return {
        categoryIncomplete: !empty && gapIndex >= 0,
        categorySince: empty ? null : `2026-10-${String(length === 30 ? 1 : 20).padStart(2, "0")}T08:00:00Z`,
        categorySeries: dates.map((date, i) => {
          if (empty) return { counts: null, coverage: "unavailable", date };
          if (i === gapIndex) return { counts: null, coverage: "unavailable", date };

          return {
            counts: { image: imageAt(i), text: textAt(i), url: urlAt(i) },
            // 分类起点（首日）为部分数据；今天范围晚于起点，为完整数据。
            coverage: length !== 1 && i === 0 ? "partial" : "complete",
            date,
          };
        }),
        favoriteItems: 2,
        imageItems: 4,
        series: dates.map((date, i) => ({
          captureEvent: empty ? 0 : 5 + i * 3,
          coverage: !empty && i === gapIndex ? "unavailable" : "complete",
          date,
          duplicateCapture: 2,
          inAppCopy: 1,
          newItem: 3 + i,
          pasteTrigger: 2 + i,
        })),
        sinceDate: "2026-10-01",
        sources: empty ? [] : [{ appName: "Chrome", captureEvent: 25, sourceAppId: "app1" }],
        topUsed: mockItems.slice(0, 5).map((i) => ({
          id: i.id,
          isSensitive: false,
          kind: i.kind,
          summary: i.summary,
          useCount: i.useCount,
        })),
        totalItems: 30,
      };
    },
    get_clipboard_sync_status: () => ({
      configured: syncFail,
      deviceId: null,
      intervalHours: 0,
      lastSyncAt: syncFail ? new Date().toISOString() : null,
      lastSyncAttemptAt: syncFail ? new Date().toISOString() : null,
      lastSyncError: syncFail ? "mock: S3 连接失败(模拟)" : null,
      lastSyncFailed: syncFail,
      nextPushSeq: 0,
      pulledDevices: 0,
      syncDueNow: false,
    }),
    get_demo_mask_state: () => demoMask.enabled,
    get_paste_queue: () => queueSnapshot(),
    get_s3_backup_config: () => ({
      bucket: "",
      configured: false,
      endpoint: "",
      hasAccessKey: false,
      hasPassword: false,
      hasSecretKey: false,
      hasWebdavPassword: false,
      intervalHours: 0,
      lastBackupAt: null,
      lastBackupFailed: false,
      lastSyncAt: null,
      lastSyncAttemptAt: null,
      lastSyncError: null,
      lastSyncFailed: syncFail,
      prefix: "",
      provider: "s3",
      region: "",
      retentionCount: 5,
      syncIntervalHours: 0,
      webdavUrl: "",
      webdavUsername: "",
    }),
    get_settings: () => structuredClone(settings),
    set_onboarding_step: (a) => {
      settings.onboarding.lastStep = a.step;
      return publishSettings();
    },
    get_storage_breakdown: () => ({
      appIconsBytes: 524288,
      databaseBytes: 1048576,
      fileIconsBytes: 262144,
      originImagesBytes: 5242880,
      otherResourcesBytes: 131072,
      thumbnailBytes: 1048576,
    }),
    get_storage_location: () => ({
      fallbackActive: false,
      isCustom: false,
      unavailablePath: null,
    }),
    get_storage_usage: () => ({
      databaseBytes: 1048576,
      resourcesBytes: 7077888,
      settingsBytes: 4096,
      totalBytes: 8130560,
    }),
    get_storage_type_stats: (a) => {
      if (options.has("emptyStorage")) return [];
      if (a?.favoritesOnly) {
        return [{ count: 2, kind: "text", subKind: null, totalSize: 5000 }];
      }
      return [
        { count: 20, kind: "text", subKind: null, totalSize: 50000 },
        { count: 4, kind: "image", subKind: null, totalSize: 2000000 },
        { count: 2, kind: "files", subKind: null, totalSize: 1200 },
        { count: 1, kind: "text", subKind: "rtf", totalSize: 800 },
      ];
    },
    list_all_apps: () => [
      {
        iconPath: options.has("appIcons")
          ? "/logo.png"
          : options.has("appIconBroken")
            ? "/mock-missing-icon.png"
            : null,
        id: "app1",
        name: "Chrome",
        platform: "windows",
      },
    ],
    list_clipboard_apps: () => [],
    list_clipboard_groups: () => structuredClone(groups),
    get_clipboard_editable_text: ({ id }) => {
      return mockItems.find((item) => item.id === id)?.content ?? null;
    },
    get_clipboard_preview_payload: ({ itemId }) => {
      const item = mockItems.find((entry) => entry.id === itemId);
      if (!item) return null;
      return { kind: item.kind, text: item.content, itemId };
    },
    update_clipboard_item_content: ({ id, content }) => {
      const item = mockItems.find((entry) => entry.id === id);
      if (!item) return null;
      item.content = content;
      item.searchText = content;
      item.summary = Array.from(content.trim()).slice(0, 256).join("");
      return { ...item };
    },
    list_clipboard_items: (a) => {
      var q = (a && a.query) || {};
      var items = mockItems;
      if (q.keyword)
        items = items.filter(
          (i) => (i.searchText || "").indexOf(q.keyword) >= 0,
        );
      if (q.favorite) items = items.filter((i) => i.isFavorite);
      if (q.pinned) items = items.filter((i) => i.isPinned);
      if (q.kind) items = items.filter((i) => i.kind === q.kind);
      if (q.groupId) {
        items = items.filter((item) => {
          return item.groupId === q.groupId;
        });
      }
      if (q.sourceAppId) {
        items = items.filter((item) => {
          return item.sourceAppId === q.sourceAppId;
        });
      }
      if (q.textFilter) {
        items = items.filter((item) => {
          if (item.kind !== "text") return false;

          return q.textFilter === "link"
            ? item.subKind === "url"
            : item.subKind === "html" || item.subKind === "rtf";
        });
      }
      var off = q.offset || 0,
        lim = q.limit || 30;
      var index = a?.anchorId ? items.findIndex((item) => item.id === a.anchorId) : -1;
      var anchor;
      if (index >= 0) {
        off = Math.max(0, index - Math.floor(lim / 2));
        anchor = { index, offset: off };
      }
      return {
        anchor,
        hasMore: off + lim < items.length,
        list: items.slice(off, off + lim),
        total: items.length,
      };
    },
    list_recycle_items: (a) => {
      var pageSize = (a && a.pageSize) || 20;
      var page = (a && a.page) || 0;
      return {
        rows: recycleRows.slice(page * pageSize, (page + 1) * pageSize),
        total: recycleRows.length,
      };
    },
    merge_clipboard_items_to_text: (a) => {
      var { ids, cleanup } = a.input;
      var texts = (ids || []).flatMap((id) => {
        var item = mockItems.find((record) => {
          return record.id === id;
        });
        return item?.kind === "text" ? [item.content] : [];
      });
      var text = texts.join("\n");
      var jsonFormatFailed = false;

      if (cleanup.formatJson) {
        try {
          text = JSON.stringify(JSON.parse(text), null, 2);
        } catch {
          jsonFormatFailed = true;
        }
      }

      return {
        jsonFormatFailed,
        mergedCount: texts.length,
        skippedCount: (ids?.length || 0) - texts.length,
        text,
      };
    },
    paste_next_from_queue: () => {
      queue.shift();
      window.__mockTauriEmit("paste-queue://updated", queueSnapshot());
      return queueSnapshot();
    },
    purge_recycle_items: (a) => {
      if (a && a.clear) {
        var removedAll = recycleRows.length;
        recycleRows.length = 0;
        return removedAll;
      }
      var before = recycleRows.length;
      ((a && a.ids) || []).forEach((id) => {
        var index = recycleRows.findIndex((row) => row.id === id);
        if (index >= 0) recycleRows.splice(index, 1);
      });
      return before - recycleRows.length;
    },
    remove_paste_queue_entries: (a) => {
      if (a && a.clear) {
        queue.length = 0;
      } else {
        var ids = new Set((a && a.ids) || []);
        for (var index = queue.length - 1; index >= 0; index--) {
          if (ids.has(queue[index].id)) queue.splice(index, 1);
        }
      }
      window.__mockTauriEmit("paste-queue://updated", queueSnapshot());
      return queueSnapshot();
    },
    reorder_paste_queue: (a) => {
      var next = ((a && a.ids) || [])
        .map((id) => queue.find((e) => e.id === id))
        .filter(Boolean);
      queue.length = 0;
      queue.push(...next);
      window.__mockTauriEmit("paste-queue://updated", queueSnapshot());
      return queueSnapshot();
    },
    restore_recycle_item: (a) => {
      var index = recycleRows.findIndex((row) => row.id === (a && a.id));
      if (index < 0) return false;
      recycleRows.splice(index, 1);
      var restored = deletedItems.get(a.id);
      if (restored) {
        mockItems.unshift(restored);
        deletedItems.delete(a.id);
      }
      window.__mockTauriEmit("clipboard://updated", {
        id: a && a.id,
        imported: true,
      });
      return true;
    },
    undo_clipboard_delete: (a) => {
      var ids = recoveryBatches.get(a.recoveryId) || [];
      var restoredCount = 0;
      for (var id of ids) {
        if (handlers.restore_recycle_item({ id })) restoredCount++;
      }
      recoveryBatches.delete(a.recoveryId);
      return { failedCount: 0, restoredCount };
    },
    set_clipboard_item_expiry: (a) => {
      var item = mockItems.find((entry) => entry.id === a.id);
      if (item) item.expiresAt = a.expiresAt;
    },
    set_demo_mask_state: (a) => {
      demoMask.enabled = Boolean(a && a.enabled);
      window.__mockTauriEmit("demo://mask", demoMask.enabled);
      return null;
    },
    update_clipboard_group: (a) => {
      var group = groups.find((entry) => entry.id === a.id);
      if (!group) return;
      Object.assign(group, a.input);
      window.__mockTauriEmit("clipboard-groups://updated", null);
    },
    "plugin:app|get_name": () => "EcoPasteSuper",
    "plugin:app|get_version": () => "1.2.0",
    "plugin:app|name": () => "EcoPasteSuper",
    "plugin:app|version": () => "1.2.0",
    "plugin:window|theme": () => settings.appearance.theme,
    "plugin:event|listen": (a) => {
      // transformCallback 在 mock 里直接返回函数本体,这里记录以支持 __mockTauriEmit。
      if (a && typeof a.handler === "function") {
        var list = tauriListeners.get(a.event) || [];
        list.push(a.handler);
        tauriListeners.set(a.event, list);
      }
      return 0;
    },
    "plugin:event|unlisten": () => {
      return;
    },
    update_settings: (a) => {
      // 深合并 patch,然后广播 settings://updated(真实链路由 Rust emit 回灌)。
      var deepMerge = (target, patch) => {
        Object.keys(patch).forEach((key) => {
          var value = patch[key];
          if (
            value &&
            typeof value === "object" &&
            !Array.isArray(value) &&
            target[key] &&
            typeof target[key] === "object" &&
            !Array.isArray(target[key])
          ) {
            deepMerge(target[key], value);
          } else {
            target[key] = value;
          }
        });
      };
      deepMerge(settings, (a && a.patch) || {});
      return publishSettings();
    },
    write_text_to_clipboard: () => null,
  };

  window.__TAURI_INTERNALS__ = {
    convertFileSrc: (filePath) => filePath,
    invoke: (cmd, args) => {
      if (!cmd.startsWith("plugin:")) window.__mockCommands.push({ args, cmd });
      if (window.__mockFailNext[cmd] > 0) {
        window.__mockFailNext[cmd]--;
        return Promise.reject({ kind: "other", message: `Mock failure: ${cmd}` });
      }
      var h = handlers[cmd];
      return Promise.resolve(h ? h(args) : null);
    },
    metadata: {
      currentWebview: { label: winLabel },
      currentWebviewLabel: winLabel,
      currentWindow: { label: winLabel },
    },
    plugins: {
      clipboard: {
        readText: () => Promise.resolve(""),
        writeText: () => Promise.resolve(),
      },
      log: {
        attachConsole: () => Promise.resolve(),
        attachLogger: () => Promise.resolve(),
      },
      opener: {
        openPath: () => Promise.resolve(),
        openUrl: () => Promise.resolve(),
      },
      os: {
        arch: () => "x86_64",
        family: () => "windows",
        kind: () => "windows",
        platform: () => "windows",
        version: () => "10",
      },
      window: { getAll: () => Promise.resolve([]) },
    },
    transformCallback: (callback, once) => {
      // @tauri-apps/api 内部用 transformCallback 注册事件回调;mock 里直接执行即可。
      return typeof callback === "function" ? callback : 0;
    },
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    plugin: {
      emit: () => Promise.resolve(),
      listen: (event, handler) => {
        var list = tauriListeners.get(event) || [];
        list.push(handler);
        tauriListeners.set(event, list);
        return Promise.resolve({ id: list.length });
      },
      unlisten: () => Promise.resolve(),
    },
    registerListener: () => Promise.resolve(0),
    unregisterListener: () => Promise.resolve(),
  };
  console.log("[tauri-mock] inline dev mock installed");
  // plugin-os 在模块顶层就读取 __TAURI_OS_PLUGIN_INTERNALS__
  window.__TAURI_OS_PLUGIN_INTERNALS__ = {
    arch: "x86_64",
    eol: "\r\n",
    family: isMac ? "unix" : "windows",
    locale: "zh-CN",
    os_type: isMac ? "Darwin" : "Windows_NT",
    platform: platform,
    version: "10",
  };
})();
