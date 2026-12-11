import { Input, InputNumber, Modal, Select } from "antd";
import { type ChangeEvent, type FC, useState } from "react";
import { useTranslation } from "react-i18next";
import type {
  CloudAutomation,
  CloudSchedule,
  SnapshotPlan,
} from "@/types/cloudSync";
import SnapshotPlanFields from "./SnapshotPlanFields";

const SCHEDULE_TYPES: CloudSchedule["kind"][] = [
  "manual",
  "interval",
  "daily",
  "cron",
];
const DEFAULT_SCHEDULES: Record<CloudSchedule["kind"], CloudSchedule> = {
  cron: { expression: "0 2 * * *", kind: "cron" },
  daily: { hour: 2, kind: "daily", minute: 0 },
  interval: { kind: "interval", minutes: 60 },
  manual: { kind: "manual" },
};

interface ScheduleFieldsProps {
  disabled: boolean;
  onChange: (schedule: CloudSchedule) => void;
  title: string;
  value: CloudSchedule;
}

/** Edit the scheduler's actual values, including local wall-clock time for daily runs. */
const ScheduleFields: FC<ScheduleFieldsProps> = (props) => {
  const { disabled, onChange, title, value } = props;
  const { t } = useTranslation("preferences");
  const [unit, setUnit] = useState<60 | 1>(
    value.kind === "interval" && value.minutes % 60 !== 0 ? 1 : 60,
  );
  const options = SCHEDULE_TYPES.map((kind) => {
    return { label: t(`cloudTasks.schedule.${kind}`), value: kind };
  });
  const changeKind = (kind: CloudSchedule["kind"]) => {
    onChange(DEFAULT_SCHEDULES[kind]);
  };
  const changeInterval = (count: number | null) => {
    onChange({ kind: "interval", minutes: (count ?? 0) * unit });
  };
  const changeUnit = (next: 1 | 60) => {
    setUnit(next);
    if (value.kind === "interval") {
      onChange({
        kind: "interval",
        minutes: Math.min(10080, (value.minutes / unit) * next),
      });
    }
  };
  const changeTime = (event: ChangeEvent<HTMLInputElement>) => {
    const [hour, minute] = event.target.value.split(":").map(Number);
    if (hour !== void 0 && minute !== void 0)
      onChange({ hour, kind: "daily", minute });
  };
  const changeCron = (event: ChangeEvent<HTMLInputElement>) => {
    onChange({ expression: event.target.value, kind: "cron" });
  };

  return (
    <section
      aria-label={title}
      className="grid gap-2 rounded-2 border border-ant-border-secondary p-3"
    >
      <h3 className="m-0 font-medium text-sm">{title}</h3>
      <div className="grid grid-cols-1 items-start gap-2 sm:grid-cols-2">
        <Select
          aria-label={title}
          disabled={disabled}
          onChange={changeKind}
          options={options}
          popupMatchSelectWidth={false}
          value={value.kind}
        />
        {value.kind === "interval" ? (
          <div className="flex gap-2">
            <InputNumber
              aria-label={t("cloudTasks.intervalValue")}
              className="min-w-0 flex-1"
              disabled={disabled}
              max={10080 / unit}
              min={1}
              onChange={changeInterval}
              precision={0}
              value={value.minutes ? value.minutes / unit : null}
            />
            <Select
              aria-label={t("cloudTasks.intervalUnit")}
              disabled={disabled}
              onChange={changeUnit}
              options={[
                { label: t("cloudTasks.minutes"), value: 1 },
                { label: t("cloudTasks.hours"), value: 60 },
              ]}
              popupMatchSelectWidth={false}
              value={unit}
            />
          </div>
        ) : null}
        {value.kind === "daily" ? (
          <Input
            aria-label={t("cloudTasks.dailyTime")}
            disabled={disabled}
            onChange={changeTime}
            type="time"
            value={`${String(value.hour).padStart(2, "0")}:${String(value.minute).padStart(2, "0")}`}
          />
        ) : null}
        {value.kind === "cron" ? (
          <Input
            aria-label={t("cloudTasks.cronExpression")}
            disabled={disabled}
            maxLength={128}
            onChange={changeCron}
            placeholder="0 2 * * *"
            value={value.expression}
          />
        ) : null}
      </div>
      {value.kind === "cron" ? (
        <span className="text-ant-secondary text-xs">
          {t("cloudTasks.cronHint")}
        </span>
      ) : null}
    </section>
  );
};

interface CloudAutomationModalProps {
  afterClose: () => void;
  initial: CloudAutomation;
  onCancel: () => void;
  onSave: (automation: CloudAutomation) => Promise<boolean>;
  open: boolean;
  target: string;
}

function validSchedule(schedule: CloudSchedule) {
  if (schedule.kind === "interval")
    return schedule.minutes > 0 && schedule.minutes <= 10080;
  if (schedule.kind === "cron") return schedule.expression.trim().length > 0;
  return true;
}

/** Collect both rules under the selected provider and save them together. */
const CloudAutomationModal: FC<CloudAutomationModalProps> = (props) => {
  const { afterClose, initial, onCancel, onSave, open, target } = props;
  const { t } = useTranslation(["preferences", "common"]);
  const [draft, setDraft] = useState(initial);
  const [saving, setSaving] = useState(false);
  const valid =
    validSchedule(draft.backup) &&
    validSchedule(draft.sync) &&
    (draft.snapshot.mode !== "categories" ||
      draft.snapshot.categories.length > 0);

  const changeSync = (sync: CloudSchedule) => {
    setDraft({ ...draft, sync });
  };
  const changeBackup = (backup: CloudSchedule) => {
    setDraft({ ...draft, backup });
  };
  const changeSnapshot = (snapshot: SnapshotPlan) => {
    setDraft({ ...draft, snapshot });
  };
  const save = async () => {
    if (!valid || saving) return;
    setSaving(true);
    try {
      if (await onSave(draft)) onCancel();
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      afterClose={afterClose}
      cancelButtonProps={{ disabled: saving }}
      cancelText={t("common:actions.cancel")}
      closable={!saving}
      confirmLoading={saving}
      keyboard={!saving}
      mask={{ closable: false }}
      okButtonProps={{ disabled: !valid }}
      okText={t("common:actions.save")}
      onCancel={onCancel}
      onOk={save}
      open={open}
      title={t("cloudTasks.scheduleTitle", { target })}
    >
      <div className="grid gap-3">
        <ScheduleFields
          disabled={saving}
          onChange={changeSync}
          title={t("cloudTasks.syncSchedule")}
          value={draft.sync}
        />
        <ScheduleFields
          disabled={saving}
          onChange={changeBackup}
          title={t("cloudTasks.backupSchedule")}
          value={draft.backup}
        />
        {draft.backup.kind !== "manual" ? (
          <div className="grid gap-2 rounded-2 border border-ant-border-secondary p-3">
            <h3 className="m-0 font-medium text-sm">
              {t("cloudTasks.snapshotMode")}
            </h3>
            <SnapshotPlanFields
              disabled={saving}
              onChange={changeSnapshot}
              value={draft.snapshot}
            />
          </div>
        ) : null}
      </div>
    </Modal>
  );
};

export default CloudAutomationModal;
