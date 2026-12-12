import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { SettingsRow } from "@/components/settings/SettingsLayout";

const CODES = [
  "invalid_url",
  "not_https",
  "dns",
  "refused",
  "tls",
  "timeout",
  "credentials",
  "not_gateway",
  "server",
  "network",
];

/** Gateway of a remote Claude Desktop (HTTPS only). Nothing but the address is stored. */
export function SshGatewayRow() {
  const { t } = useTranslation();
  const [saved, setSaved] = useState("");
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<{ ok: boolean; text: string } | null>(
    null,
  );
  useEffect(() => {
    let live = true;
    invoke<string | null>("get_desktop_ssh_gateway")
      .then((url) => {
        if (!live) return;
        setSaved(url ?? "");
        setValue(url ?? "");
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, []);
  const message = (error: unknown) => {
    const code = String(error);
    return CODES.includes(code)
      ? t(`instances.sshError.${code}`)
      : t("instances.sshError.network");
  };
  async function test() {
    setBusy(true);
    setStatus(null);
    try {
      await invoke("test_desktop_ssh_gateway", { url: value });
      setStatus({ ok: true, text: t("instances.sshOk") });
    } catch (error) {
      setStatus({ ok: false, text: message(error) });
    } finally {
      setBusy(false);
    }
  }
  async function save() {
    setBusy(true);
    try {
      await invoke("set_desktop_ssh_gateway", { url: value.trim() || null });
      setSaved(value.trim());
      setStatus(null);
    } catch (error) {
      toast.error(message(error));
    } finally {
      setBusy(false);
    }
  }
  const empty = !value.trim();
  return (
    <SettingsRow
      label={t("instances.ssh")}
      help={{ title: t("instances.ssh"), body: t("instances.sshHelp") }}
      description={
        status && (
          <span
            role="status"
            className={status.ok ? "text-success-text" : "text-danger-text"}
          >
            {status.text}
          </span>
        )
      }
      control={
        <div className="flex items-center gap-2">
          <Input
            className="w-48"
            inputMode="url"
            placeholder="https://"
            value={value}
            aria-label={t("instances.ssh")}
            onChange={(e) => {
              setValue(e.target.value);
              setStatus(null);
            }}
          />
          <Button
            variant="neutral"
            size="compact"
            disabled={busy || empty}
            onClick={() => void test()}
          >
            {t("instances.sshTest")}
          </Button>
          <Button
            variant="solid"
            size="compact"
            disabled={busy || value.trim() === saved}
            onClick={() => void save()}
          >
            {t("instances.sshSave")}
          </Button>
        </div>
      }
    />
  );
}
