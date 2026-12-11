import { Button, Input, Modal } from "antd";
import { type ChangeEvent, type FC, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { setClipboardItemExpiry } from "@/commands";
import type { ClipboardItem } from "@/types/clipboard";

interface ExpiryModalProps {
  item: ClipboardItem;
  onCancel: () => void;
  onSaved: (id: string, expiresAt: string | null) => void;
}

const HOUR_MS = 60 * 60 * 1_000;

/** datetime-local expects local wall time, while persistence expects UTC. */
function toLocalInput(date: Date) {
  const local = new Date(date.getTime() - date.getTimezoneOffset() * 60_000);
  return local.toISOString().slice(0, 16);
}

/** Edit the local expiry of one history record. */
const ExpiryModal: FC<ExpiryModalProps> = (props) => {
  const { item, onCancel, onSaved } = props;
  const { t } = useTranslation(["clipboard", "common"]);
  const inputId = useId();
  const [value, setValue] = useState(() => {
    return item.expiresAt ? toLocalInput(new Date(item.expiresAt)) : "";
  });
  const [saving, setSaving] = useState(false);
  const [invalid, setInvalid] = useState(false);
  const isProtected = item.isFavorite || item.isPinned;

  const handleChange = (event: ChangeEvent<HTMLInputElement>) => {
    setInvalid(false);
    setValue(event.target.value);
  };

  const handleChooseHour = () => {
    setInvalid(false);
    setValue(toLocalInput(new Date(Date.now() + HOUR_MS)));
  };

  const handleChooseDay = () => {
    setInvalid(false);
    setValue(toLocalInput(new Date(Date.now() + 24 * HOUR_MS)));
  };

  const persist = async (expiresAt: string | null) => {
    setSaving(true);

    try {
      await setClipboardItemExpiry(item.id, expiresAt);
      onSaved(item.id, expiresAt);
    } catch {
      // The command wrapper reports the error and leaves the form open.
    } finally {
      setSaving(false);
    }
  };

  const handleSave = () => {
    const date = new Date(value);

    if (!Number.isFinite(date.getTime()) || date.getTime() <= Date.now()) {
      setInvalid(true);
      return;
    }

    void persist(date.toISOString());
  };

  const handleClear = () => {
    void persist(null);
  };

  return (
    <Modal
      cancelButtonProps={{ disabled: saving }}
      cancelText={t("common:actions.cancel")}
      closable={!saving}
      confirmLoading={saving}
      keyboard={!saving}
      mask={{ closable: false }}
      okButtonProps={{ disabled: isProtected || !value }}
      okText={t("common:actions.save")}
      onCancel={onCancel}
      onOk={handleSave}
      open
      title={t("clipboard:expiry.title")}
    >
      <div className="flex flex-col gap-3 text-sm">
        <p className="m-0 text-ant-secondary">
          {t("clipboard:expiry.description")}
        </p>
        {isProtected ? (
          <p className="m-0">{t("clipboard:expiry.protected")}</p>
        ) : null}
        <div className="flex flex-wrap gap-2">
          <Button disabled={isProtected || saving} onClick={handleChooseHour}>
            {t("clipboard:expiry.inHour")}
          </Button>
          <Button disabled={isProtected || saving} onClick={handleChooseDay}>
            {t("clipboard:expiry.inDay")}
          </Button>
        </div>
        <label className="flex flex-col gap-1" htmlFor={inputId}>
          {t("clipboard:expiry.localTime")}
          <Input
            aria-invalid={invalid}
            disabled={isProtected || saving}
            id={inputId}
            onChange={handleChange}
            status={invalid ? "error" : void 0}
            type="datetime-local"
            value={value}
          />
        </label>
        {invalid ? <p role="alert">{t("clipboard:expiry.future")}</p> : null}
        {item.expiresAt ? (
          <Button
            className="self-start"
            disabled={saving}
            onClick={handleClear}
          >
            {t("clipboard:expiry.clear")}
          </Button>
        ) : null}
      </div>
    </Modal>
  );
};

export default ExpiryModal;
