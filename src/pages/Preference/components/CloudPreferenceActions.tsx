import { Button, Checkbox, Modal, Popconfirm } from "antd";
import { type FC, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  applyCloudPreferences,
  previewCloudPreferences,
  uploadCloudPreferences,
} from "@/commands";
import type {
  CloudPreferenceSection,
  CloudPreferencesPreview,
  CloudProvider,
} from "@/types/cloudSync";
import { getMessageApi } from "@/utils/feedback";

interface CloudPreferenceActionsProps {
  disabled: boolean;
  provider: CloudProvider;
  target: string;
}

/** Upload and apply preferences independently of clipboard history on the selected target. */
const CloudPreferenceActions: FC<CloudPreferenceActionsProps> = (props) => {
  const { disabled, provider, target } = props;
  const { t, i18n } = useTranslation(["preferences", "common"]);
  const [uploading, setUploading] = useState(false);
  const [loading, setLoading] = useState(false);
  const [applying, setApplying] = useState(false);
  const [preview, setPreview] = useState<CloudPreferencesPreview | null>(null);
  const [open, setOpen] = useState(false);
  const [sections, setSections] = useState<CloudPreferenceSection[]>([]);
  const locked = disabled || uploading || loading || applying;

  const upload = async () => {
    setUploading(true);
    try {
      await uploadCloudPreferences(provider);
      getMessageApi().success(t("cloudTasks.preferencesUploaded"));
    } catch {
      // IPC displays the reason.
    } finally {
      setUploading(false);
    }
  };
  const load = async () => {
    setLoading(true);
    try {
      setPreview(await previewCloudPreferences(provider));
      setSections([]);
      setOpen(true);
    } catch {
      // IPC displays the reason.
    } finally {
      setLoading(false);
    }
  };
  const close = () => {
    setOpen(false);
  };
  const clear = () => {
    setPreview(null);
  };
  const apply = async () => {
    if (!preview || sections.length === 0) return;
    setApplying(true);
    try {
      await applyCloudPreferences(provider, preview.revision, sections);
      getMessageApi().success(t("cloudTasks.preferencesApplied"));
      close();
    } catch {
      // Keep selections when applying fails.
    } finally {
      setApplying(false);
    }
  };
  const options = preview?.sections.map((section) => {
    return {
      label: t(`cloudTasks.preferenceSections.${section}`),
      value: section,
    };
  });

  return (
    <>
      <div className="flex flex-wrap gap-2">
        <Popconfirm
          cancelText={t("common:actions.cancel")}
          okText={t("cloudTasks.uploadPreferences")}
          onConfirm={upload}
          title={t("cloudTasks.confirmUpload", { target })}
        >
          <Button disabled={locked} loading={uploading} size="small">
            {t("cloudTasks.uploadPreferences")}
          </Button>
        </Popconfirm>
        <Button disabled={locked} loading={loading} onClick={load} size="small">
          {t("cloudTasks.applyPreferences")}
        </Button>
      </div>
      <Modal
        afterClose={clear}
        cancelButtonProps={{ disabled: applying }}
        cancelText={t("common:actions.cancel")}
        closable={!applying}
        confirmLoading={applying}
        keyboard={!applying}
        mask={{ closable: false }}
        okButtonProps={{ disabled: sections.length === 0 }}
        okText={t("cloudTasks.applySelected")}
        onCancel={close}
        onOk={apply}
        open={open}
        title={t("cloudTasks.applyPreferences")}
      >
        {preview ? (
          <div className="grid gap-3">
            <div className="text-ant-secondary text-sm">
              {target} · {preview.device} ·{" "}
              {new Date(preview.uploadedAt).toLocaleString(i18n.language)}
            </div>
            <Checkbox.Group
              aria-label={t("cloudTasks.selectPreferences")}
              className="flex flex-col gap-2"
              disabled={applying}
              onChange={setSections}
              options={options}
              value={sections}
            />
          </div>
        ) : null}
      </Modal>
    </>
  );
};

export default CloudPreferenceActions;
