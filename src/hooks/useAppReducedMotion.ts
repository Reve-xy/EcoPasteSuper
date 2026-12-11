import { createContext, useContext, useSyncExternalStore } from "react";

const REDUCED_MOTION_QUERY = "(prefers-reduced-motion: reduce)";

export const ReducedMotionContext = createContext(false);

const subscribeToSystemMotion = (listener: () => void) => {
  const media = window.matchMedia(REDUCED_MOTION_QUERY);
  media.addEventListener("change", listener);

  return () => {
    media.removeEventListener("change", listener);
  };
};

const getSystemMotionPreference = () => {
  return window.matchMedia(REDUCED_MOTION_QUERY).matches;
};

/** Watch the operating system preference in this WebView. */
export function useSystemReducedMotion() {
  return useSyncExternalStore(
    subscribeToSystemMotion,
    getSystemMotionPreference,
  );
}

/** Read the effective system and application preference. */
export function useAppReducedMotion() {
  return useContext(ReducedMotionContext);
}
