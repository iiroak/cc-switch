import { useEffect, useState, useRef } from "react";
import { useTranslation } from "react-i18next";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog";
import {
  Select,
  SelectTrigger,
  SelectValue,
  SelectContent,
  SelectItem,
} from "@/components/ui/select";
import { SettingsRow } from "@/components/settings/SettingsLayout";
type Request = {
  id: string;
  seq: number;
  name: string;
  automatic: boolean;
  force?: boolean;
};
export function RestartRow({
  name,
  policy,
  onChange,
}: {
  name: string;
  policy: string;
  onChange: (v: string) => void;
}) {
  const { t } = useTranslation();
  return (
    <SettingsRow
      label={name}
      control={
        <Select value={policy} onValueChange={onChange}>
          <SelectTrigger id={`restart-policy-${name}`} className="w-52">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {["never", "askChoice", "auto"].map((v) => (
              <SelectItem value={v === "askChoice" ? "ask" : v} key={v}>
                {t("instances." + v)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      }
    />
  );
}
export function InstanceRestart() {
  const { t } = useTranslation(),
    [queue, setQueue] = useState<Request[]>([]),
    busy = useRef(false);
  const item = queue[0];
  useEffect(() => {
    if (!/Windows/i.test(navigator.userAgent)) return;
    const stop = listen<Request>("desktop-restart-request", ({ payload: p }) =>
      setQueue((q) => [...q.filter((x) => x.id !== p.id), p]),
    );
    return () => {
      void stop.then((fn) => fn());
    };
  }, []);
  function dismiss() {
    setQueue((q) => q.filter((x) => x !== item));
  }
  async function restart() {
    if (!item || busy.current) return;
    busy.current = true;
    try {
      const status = await invoke<string>("desktop_restart_answer", {
        id: item.id,
        seq: item.seq,
        force: !!item.force,
      });
      if (status === "confirm")
        setQueue((q) =>
          q.map((x) =>
            x === item ? { ...item, force: true, automatic: false } : x,
          ),
        );
      else dismiss();
    } catch {
      toast.error(t("instances.stopped"));
      dismiss();
    } finally {
      busy.current = false;
    }
  }
  useEffect(() => {
    if (item?.automatic) void restart();
  }, [item]);
  if (!item || item.automatic) return null;
  return (
    <Dialog
      open
      onOpenChange={(o) => {
        if (!o) dismiss();
      }}
    >
      <DialogContent>
        <DialogTitle>{item.name}</DialogTitle>
        <DialogDescription>
          {t(item.force ? "instances.force" : "instances.confirm", {
            name: item.name,
          })}
        </DialogDescription>
        <DialogFooter>
          <Button autoFocus variant="neutral" onClick={dismiss}>
            {t("common.cancel")}
          </Button>
          <Button variant="solid" onClick={() => void restart()}>
            {t(item.force ? "instances.kill" : "instances.restart")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
