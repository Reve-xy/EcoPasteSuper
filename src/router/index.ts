import { Spin } from "antd";
import { createElement, type FC } from "react";
import { createHashRouter, RouterProvider } from "react-router";
import Clipboard from "@/pages/Clipboard";

const WindowLoading = () => {
  return createElement(Spin, { fullscreen: true });
};

const router = createHashRouter([
  {
    Component: Clipboard,
    path: "/",
  },
  {
    HydrateFallback: WindowLoading,
    lazy: async () => {
      const { default: Component } = await import("@/pages/Preference");
      return { Component };
    },
    path: "/preference",
  },
  {
    HydrateFallback: WindowLoading,
    lazy: async () => {
      const { default: Component } = await import("@/pages/Onboarding");
      return { Component };
    },
    path: "/onboarding",
  },
  {
    HydrateFallback: WindowLoading,
    lazy: async () => {
      const { default: Component } = await import("@/pages/ContextMenu");
      return { Component };
    },
    path: "/context-menu",
  },
  {
    HydrateFallback: WindowLoading,
    lazy: async () => {
      const { ContextSubmenu: Component } = await import("@/pages/ContextMenu");
      return { Component };
    },
    path: "/context-submenu",
  },
  {
    HydrateFallback: WindowLoading,
    lazy: async () => {
      const { default: Component } = await import("@/pages/Preview");
      return { Component };
    },
    path: "/preview",
  },
  {
    HydrateFallback: WindowLoading,
    lazy: async () => {
      const { default: Component } = await import("@/pages/Update");
      return { Component };
    },
    path: "/update",
  },
]);

const WindowRouter: FC = () => {
  return createElement(RouterProvider, { router });
};

export default WindowRouter;
