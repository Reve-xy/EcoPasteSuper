import { useMount } from "ahooks";
import { Button, Input } from "antd";
import { type ChangeEvent, type FC, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  hasUpdateGitHubToken,
  isGitHubUpdateAccessError,
  openExternalUrl,
  saveUpdateGitHubToken,
} from "@/commands";
import { GITHUB_FINE_GRAINED_TOKEN_URL } from "@/constants/urls";

interface GitHubAccessPanelProps {
  onCancel: () => void;
  onSaved: () => Promise<void>;
}

/** Configures the read credential for GitHub releases on this device. */
const GitHubAccessPanel: FC<GitHubAccessPanelProps> = (props) => {
  const { onCancel, onSaved } = props;
  const { t } = useTranslation(["update", "common"]);
  const [token, setToken] = useState("");
  const [configured, setConfigured] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useMount(async () => {
    try {
      setConfigured(await hasUpdateGitHubToken());
    } catch {
      setError(t("github.loadFailed"));
    }
  });

  const changeToken = (event: ChangeEvent<HTMLInputElement>) => {
    setToken(event.target.value);
  };

  const applyToken = async (value: string | null) => {
    setBusy(true);
    setError("");

    try {
      await saveUpdateGitHubToken(value);
    } catch (cause) {
      setError(
        t(
          isGitHubUpdateAccessError(cause)
            ? "github.accessDenied"
            : "github.saveFailed",
        ),
      );
      setBusy(false);
      return;
    }

    setToken("");
    await onSaved();
  };

  const saveToken = async () => {
    const value = token.trim();
    if (busy || !value) return;
    await applyToken(value);
  };

  const removeToken = async () => {
    await applyToken(null);
  };

  const openTokenPage = async () => {
    try {
      await openExternalUrl(GITHUB_FINE_GRAINED_TOKEN_URL);
    } catch {
      // The shared command handler already reports navigation errors.
    }
  };

  return (
    <main className="box-border flex h-screen flex-col gap-2 overflow-y-auto bg-ant-container px-6 py-4 text-ant-text">
      <h1 className="m-0 font-semibold text-base">{t("github.title")}</h1>

      <p className="m-0 text-ant-secondary text-sm">
        {t("github.description")}{" "}
        <Button className="h-auto p-0" onClick={openTokenPage} type="link">
          {t("github.create")}
        </Button>
      </p>

      <Input.Password
        aria-label={t("github.token")}
        autoComplete="new-password"
        disabled={busy}
        onChange={changeToken}
        onPressEnter={saveToken}
        placeholder={
          configured ? t("github.configured") : t("github.placeholder")
        }
        status={error ? "error" : void 0}
        value={token}
      />

      {error ? (
        <p className="m-0 text-ant-error text-xs" role="alert">
          {error}
        </p>
      ) : null}

      <footer className="mt-auto flex items-center gap-2 pt-1">
        {configured ? (
          <Button
            className="p-0"
            disabled={busy}
            onClick={removeToken}
            type="link"
          >
            {t("github.remove")}
          </Button>
        ) : null}

        <span className="mr-auto" />
        <Button disabled={busy} onClick={onCancel} shape="round">
          {t("actions.cancel")}
        </Button>
        <Button
          disabled={!token.trim()}
          loading={busy}
          onClick={saveToken}
          shape="round"
          type="primary"
        >
          {t("github.save")}
        </Button>
      </footer>
    </main>
  );
};

export default GitHubAccessPanel;
