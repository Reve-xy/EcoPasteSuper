import { listen } from "@tauri-apps/api/event";
import { useMount, useUnmount } from "ahooks";
import { Spin } from "antd";
import { motion } from "motion/react";
import { type FC, useLayoutEffect, useRef, useState } from "react";
import { useSnapshot } from "valtio";
import {
  type ClipboardPreviewState,
  clipboardPreviewRendered,
  getClipboardPreviewState,
} from "@/commands";
import { TAURI_EVENT } from "@/constants/events";
import { WINDOW_LABEL } from "@/constants/windows";
import { useAppReducedMotion } from "@/hooks/useAppReducedMotion";
import { useTauriListen } from "@/hooks/useTauriListen";
import { settingsState } from "@/stores/settings";
import { cn } from "@/utils/cn";
import { log } from "@/utils/log";
import { cacheKey } from "./cache";
import { PreviewContent, PreviewHeader } from "./components/PreviewContent";
import PreviewContentTransition from "./components/PreviewContentTransition";
import {
  PREVIEW_CONNECTOR_VARIANTS,
  PREVIEW_PANEL_TRANSITION,
  PREVIEW_PANEL_VARIANTS,
} from "./constants";
import { resolveConnector } from "./geometry";
import { usePreviewPayload, usePreviewRenderState } from "./hooks";
import {
  rectStyle,
  resolveDynamicPanelRect,
  resolveEffectivePanelSize,
  resolveMeasurePanelStyle,
} from "./layout";
import { hasMeasuredPanelSize, useMeasuredPanelSize } from "./measurement";
import { usePreviewMotion } from "./motion";

const EMPTY_RECT = {
  height: 1,
  left: 0,
  top: 0,
  width: 1,
};
const EMPTY_POINT = { x: 0, y: 0 };
const EMPTY_CONNECTOR = {
  control1: EMPTY_POINT,
  control2: EMPTY_POINT,
  path: "M 0 0 C 0 0 0 0 0 0",
  source: EMPTY_POINT,
  sourceDot: EMPTY_POINT,
  sourceSide: "right",
  target: EMPTY_POINT,
  targetDot: EMPTY_POINT,
  targetSide: "left",
} as const;

interface BeforeDestroyPayload {
  label: string;
}

/**
 * 系统级剪贴板预览窗口。
 * 预览窗口自身常驻透明 overlay，按 `itemId + updatedAt` 缓存最近内容并渲染基础 Content Viewer。
 */
const Preview: FC = () => {
  const [previewState, setPreviewState] =
    useState<ClipboardPreviewState | null>(null);
  const [payloadResetToken, setPayloadResetToken] = useState(0);
  const panelMeasureRef = useRef<HTMLDivElement>(null);
  const listenerGeneration = useRef(0);
  const stopListening = useRef<(() => void) | undefined>(void 0);
  const { clipboard } = useSnapshot(settingsState);
  const reduceMotion = useAppReducedMotion();
  const redactSecrets = clipboard.sensitive.redactSecrets;
  const renderState = usePreviewRenderState(previewState);
  const { loadingItemId, payload } = usePreviewPayload(
    previewState,
    payloadResetToken,
  );
  const measuredPanelSize = useMeasuredPanelSize(panelMeasureRef);
  const active = previewState !== null;
  const visibleState = previewState ?? (reduceMotion ? null : renderState);
  const effectivePanelSize = visibleState
    ? resolveEffectivePanelSize(visibleState.layout, measuredPanelSize, payload)
    : measuredPanelSize;
  const panelRect = visibleState
    ? resolveDynamicPanelRect(visibleState.layout, effectivePanelSize)
    : EMPTY_RECT;
  const panelMeasureStyle = visibleState
    ? resolveMeasurePanelStyle(visibleState.layout)
    : void 0;
  const connector = visibleState
    ? resolveConnector(visibleState.layout.sourceRect, panelRect)
    : EMPTY_CONNECTOR;
  const motionLayout = usePreviewMotion(
    active,
    visibleState?.sessionId ?? null,
    hasMeasuredPanelSize(effectivePanelSize),
    panelRect,
    connector,
  );

  useMount(async () => {
    const generation = ++listenerGeneration.current;
    let receivedEvent = false;
    try {
      const stop = await listen<ClipboardPreviewState | null>(
        TAURI_EVENT.PREVIEW_UPDATED,
        (event) => {
          if (listenerGeneration.current !== generation) return;
          receivedEvent = true;
          setPreviewState(event.payload);
        },
      );
      if (listenerGeneration.current !== generation) {
        stop();
        return;
      }
      stopListening.current = stop;
      const state = await getClipboardPreviewState();
      if (!receivedEvent && listenerGeneration.current === generation) {
        setPreviewState(state);
      }
    } catch (error) {
      log.error("load preview state failed", error);
    }
  });

  useUnmount(() => {
    listenerGeneration.current++;
    stopListening.current?.();
  });

  const requestId = previewState?.requestId;
  useLayoutEffect(() => {
    if (requestId) void clipboardPreviewRendered(requestId);
  }, [requestId]);

  const handleBeforeDestroy = (event: { payload: BeforeDestroyPayload }) => {
    if (event.payload.label !== WINDOW_LABEL.PREVIEW) return;

    setPreviewState(null);
    setPayloadResetToken((current) => {
      return current + 1;
    });
  };

  useTauriListen<BeforeDestroyPayload>(
    TAURI_EVENT.WINDOW_BEFORE_DESTROY,
    handleBeforeDestroy,
  );

  if (!visibleState) {
    return <div className="fixed inset-0 overflow-hidden bg-transparent" />;
  }

  const isLoading = loadingItemId !== null;
  const payloadKey = payload ? cacheKey(payload, redactSecrets) : "empty";
  const { layout } = visibleState;
  const svgStyle = rectStyle(layout.overlayRect);
  const panelTransition = reduceMotion
    ? { duration: 0 }
    : PREVIEW_PANEL_TRANSITION;

  return (
    <div className="fixed inset-0 overflow-hidden bg-transparent">
      <div
        className="absolute overflow-hidden bg-transparent"
        style={{
          ...svgStyle,
          left: -layout.viewportRect.left,
          top: -layout.viewportRect.top,
        }}
      >
        <motion.svg
          animate={active ? "open" : "closed"}
          aria-hidden="true"
          className="pointer-events-none absolute inset-0 z-10 overflow-visible"
          initial="closed"
          role="presentation"
          style={svgStyle}
          transition={panelTransition}
          variants={PREVIEW_CONNECTOR_VARIANTS}
          viewBox={`0 0 ${layout.overlayRect.width} ${layout.overlayRect.height}`}
        >
          <motion.path
            className="stroke-ant-primary"
            d={motionLayout.path}
            fill="none"
            strokeLinecap="round"
            strokeWidth="2"
          />
          <motion.circle
            className="fill-ant-container stroke-ant-primary"
            cx={motionLayout.sourceDotX}
            cy={motionLayout.sourceDotY}
            r="4"
            strokeWidth="2.5"
          />
          <motion.circle
            className="fill-ant-container stroke-ant-primary"
            cx={motionLayout.targetDotX}
            cy={motionLayout.targetDotY}
            r="4"
            strokeWidth="2.5"
          />
        </motion.svg>

        <div
          aria-hidden="true"
          className="pointer-events-none invisible absolute top-0 left-0 z-0 flex w-fit min-w-72 max-w-120 flex-col overflow-visible rounded-2 border border-ant-border bg-ant-container/95 shadow-lg backdrop-blur"
          ref={panelMeasureRef}
          style={panelMeasureStyle}
        >
          <PreviewHeader payload={payload} />

          {shouldRenderMeasuredContent(payload) && (
            <div className="min-h-0">
              <PreviewContent payload={payload} />
            </div>
          )}
        </div>

        <motion.div
          animate={active ? "open" : "closed"}
          className="absolute z-5 flex max-h-120 min-w-72 max-w-120 flex-col overflow-hidden rounded-2 border border-ant-border bg-ant-container/95 shadow-lg backdrop-blur"
          initial="closed"
          style={motionLayout.panelStyle}
          transition={panelTransition}
          variants={PREVIEW_PANEL_VARIANTS}
        >
          <PreviewContentTransition contentKey={payloadKey}>
            <PreviewHeader payload={payload} />

            <div
              className={cn(
                "min-h-0 flex-1 overflow-hidden transition-opacity",
                {
                  "opacity-60": isLoading && payload !== null,
                },
              )}
            >
              <PreviewContent payload={payload} />
            </div>
          </PreviewContentTransition>

          {isLoading && (
            <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-ant-mask/10">
              <Spin size="small" />
            </div>
          )}
        </motion.div>
      </div>
    </div>
  );
};

function shouldRenderMeasuredContent(
  payload: ReturnType<typeof usePreviewPayload>["payload"],
) {
  if (!payload) return true;

  return payload.kind === "image";
}

export default Preview;
