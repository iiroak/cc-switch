import { useMemo, useState, type ComponentProps } from "react";
import { useTranslation } from "react-i18next";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { toast } from "@/lib/toast";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
  DialogDescription,
} from "@/components/ui/dialog";
import {
  SettingsRow,
  SettingsSwitchRow,
} from "@/components/settings/SettingsLayout";
import { DirectoryInput } from "@/components/settings/DirectorySettings";
import { ModeTabs } from "@/components/providers/mode/ModeTabs";
import {
  ProviderList,
  type SwitchModeProps,
} from "@/components/providers/ProviderList";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { getRoutingReason } from "@/utils/routingReason";
import type { AppMode } from "@/types/proxy";
import type { Provider } from "@/types";
import { SshGatewayRow } from "@/components/DesktopSsh";
import { ArrowDown, ArrowUp, ExternalLink, Trash2 } from "lucide-react";
type Options = {
  mode: AppMode | "";
  provider: string | null;
  members: string[];
  hidden: boolean;
  gateway: string;
  restart: string;
};
export type Profile = {
  name: string;
  id: string;
  root: string;
  options: Options;
};
const defaults: Options = {
  mode: "",
  provider: null,
  members: [],
  hidden: false,
  gateway: "",
  restart: "",
};
const key = ["desktop-profiles"];
export function useDesktopProfiles() {
  return (
    useQuery({
      queryKey: key,
      enabled: /Windows/i.test(navigator.userAgent),
      queryFn: async () =>
        (await invoke<Profile[]>("desktop_profiles")).map((p) => ({
          ...p,
          options: { ...defaults, ...p.options },
        })),
    }).data ?? []
  );
}
/** id -> name of the registered profiles, for labelling usage rows. */
export function useProfileNames(): ReadonlyMap<string, string> {
  const profiles = useDesktopProfiles();
  return useMemo(
    () => new Map(profiles.map((p) => [p.id, p.name])),
    [profiles],
  );
}
export function LaunchProfile({ p }: { p: Profile }) {
  const { t } = useTranslation();
  return (
    <Button
      variant="neutral"
      size="compact"
      onClick={() =>
        void invoke("launch_desktop_profile", { id: p.id }).catch(() =>
          toast.error(t("instances.error")),
        )
      }
    >
      <ExternalLink className="size-4" />
      {t("instances.open")}
    </Button>
  );
}
function useUpdate() {
  const client = useQueryClient(),
    { t } = useTranslation();
  return async (p: Profile, changes: Partial<Options>, moveBy = 0) => {
    try {
      const changed = await invoke<boolean>("set_instance", {
        id: p.id,
        options: { ...p.options, ...changes },
        moveBy,
      });
      await client.invalidateQueries({ queryKey: key });
      if (changed)
        window.dispatchEvent(
          new CustomEvent("instance-change", { detail: p.id }),
        );
      return true;
    } catch {
      toast.error(t("instances.error"));
      return false;
    }
  };
}
export function ProfileConfig() {
  const profiles = useDesktopProfiles(),
    client = useQueryClient(),
    update = useUpdate(),
    { t } = useTranslation();
  const [draft, set] = useState<Profile | null>(null),
    [busy, lock] = useState(false),
    [copyFrom, setCopyFrom] = useState(""),
    [doomed, setDoomed] = useState<Profile | null>(null),
    [typed, setTyped] = useState("");
  if (!/Windows/i.test(navigator.userAgent)) return null;
  async function save(p: Profile, remove = false) {
    lock(true);
    try {
      const id = await invoke<string | undefined>("save_desktop_profile", {
        id: p.id || null,
        name: p.name,
        root: p.root || null,
        remove,
      });
      if (p.id && !remove && !(await update(p, p.options))) return;
      const source =
        !p.id && !remove ? profiles.find((x) => x.id === copyFrom) : undefined;
      if (
        source &&
        id &&
        !(await update({ ...p, id, options: defaults }, source.options))
      )
        return;
      await client.invalidateQueries({ queryKey: key });
      set(null);
    } catch {
      toast.error(t("instances.error"));
    } finally {
      lock(false);
    }
  }
  async function destroy(p: Profile) {
    lock(true);
    try {
      await invoke("delete_desktop_profile", { id: p.id, confirm: typed });
      await client.invalidateQueries({ queryKey: key });
      setDoomed(null);
      set(null);
    } catch {
      toast.error(t("instances.deleteError"));
    } finally {
      lock(false);
    }
  }
  return (
    <>
      <SshGatewayRow />
      <SettingsRow
        label={t("instances.profiles")}
        help={{ title: t("instances.profiles"), body: t("instances.help") }}
        control={
          <Button
            variant="neutral"
            size="compact"
            onClick={() => {
              setCopyFrom("");
              set({ id: "", root: "", name: "", options: defaults });
            }}
          >
            {t("instances.clone")}
          </Button>
        }
      />
      {profiles.map((p, i) => (
        <SettingsRow
          key={p.id}
          label={p.name}
          description={
            <span className="block truncate" title={p.root}>
              {p.root}
            </span>
          }
          control={
            <div className="flex items-center gap-1">
              <Button
                variant="quiet"
                size="icon"
                aria-label={t("instances.up")}
                disabled={!i}
                onClick={() => void update(p, {}, -1)}
              >
                <ArrowUp className="size-4" />
              </Button>
              <Button
                variant="quiet"
                size="icon"
                aria-label={t("instances.down")}
                disabled={i === profiles.length - 1}
                onClick={() => void update(p, {}, 1)}
              >
                <ArrowDown className="size-4" />
              </Button>
              <LaunchProfile p={p} />
              <Button variant="neutral" size="compact" onClick={() => set(p)}>
                {t("instances.manage")}
              </Button>
            </div>
          }
        />
      ))}
      <Dialog
        open={!!draft}
        onOpenChange={(o) => {
          if (!o && !busy) set(null);
        }}
      >
        {draft && (
          <DialogContent>
            <DialogHeader>
              <DialogTitle>
                {draft.id ? t("instances.manage") : t("instances.clone")}
              </DialogTitle>
              <DialogDescription>{t("instances.help")}</DialogDescription>
            </DialogHeader>
            <div className="space-y-3 px-6">
              <label className="block space-y-1.5 text-body">
                {t("instances.name")}
                <Input
                  value={draft.name}
                  maxLength={48}
                  onChange={(e) => set({ ...draft, name: e.target.value })}
                />
              </label>
              {!draft.id && profiles.length > 0 && (
                <SettingsRow
                  label={t("instances.copyFrom")}
                  help={{
                    title: t("instances.copyFrom"),
                    body: t("instances.copyHelp"),
                  }}
                  control={
                    <Select
                      value={copyFrom || "none"}
                      onValueChange={(v) => setCopyFrom(v === "none" ? "" : v)}
                    >
                      <SelectTrigger
                        className="w-52"
                        aria-label={t("instances.copyFrom")}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="none">
                          {t("instances.copyNone")}
                        </SelectItem>
                        {profiles.map((x) => (
                          <SelectItem key={x.id} value={x.id}>
                            {x.name}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  }
                />
              )}
              {!draft.id ? (
                <DirectoryInput
                  label={t("instances.folder")}
                  value={draft.root}
                  resolvedValue=""
                  placeholder={t("instances.auto")}
                  onChange={(root) => set({ ...draft, root: root || "" })}
                  onBrowse={async () => {
                    const root = await open({
                      directory: true,
                      multiple: false,
                    });
                    if (root) set({ ...draft, root });
                  }}
                  onReset={async () => set({ ...draft, root: "" })}
                />
              ) : (
                <>
                  <SettingsSwitchRow
                    label={t("instances.show")}
                    checked={!draft.options.hidden}
                    onCheckedChange={(show) =>
                      set({
                        ...draft,
                        options: { ...draft.options, hidden: !show },
                      })
                    }
                  />
                  <SettingsRow
                    label={t("instances.restartPolicy")}
                    control={
                      <Select
                        value={draft.options.restart || "never"}
                        onValueChange={(restart) =>
                          set({
                            ...draft,
                            options: { ...draft.options, restart },
                          })
                        }
                      >
                        <SelectTrigger
                          id={`restart-policy-${draft.id}`}
                          className="w-52"
                        >
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value="never">
                            {t("instances.never")}
                          </SelectItem>
                          <SelectItem value="ask">
                            {t("instances.askChoice")}
                          </SelectItem>
                          <SelectItem value="auto">
                            {t("instances.autoRestart")}
                          </SelectItem>
                        </SelectContent>
                      </Select>
                    }
                  />
                  <label className="block space-y-1.5 text-body">
                    {t("instances.gateway")}
                    <Input
                      placeholder={t("instances.auto")}
                      value={draft.options.gateway}
                      onChange={(e) =>
                        set({
                          ...draft,
                          options: {
                            ...draft.options,
                            gateway: e.target.value,
                          },
                        })
                      }
                    />
                  </label>
                </>
              )}
            </div>
            <DialogFooter>
              {draft.id && (
                <Button
                  variant="quiet"
                  disabled={busy}
                  onClick={() => {
                    setTyped("");
                    setDoomed(draft);
                  }}
                >
                  <Trash2 className="size-4" />
                  {t("instances.delete")}
                </Button>
              )}
              {draft.id && (
                <Button
                  variant="neutral"
                  disabled={busy}
                  onClick={() =>
                    void invoke("request_instance_restart", {
                      id: draft.id,
                    }).catch(() => toast.error(t("instances.error")))
                  }
                >
                  {t("instances.restart")}
                </Button>
              )}
              {draft.id && (
                <Button
                  variant="quiet"
                  disabled={busy}
                  onClick={() => void save(draft, true)}
                >
                  {t("instances.unlink")}
                </Button>
              )}
              <Button variant="neutral" onClick={() => set(null)}>
                {t("common.cancel")}
              </Button>
              <Button
                variant="solid"
                disabled={busy || !draft.name.trim()}
                onClick={() => void save(draft)}
              >
                {t("common.save")}
              </Button>
            </DialogFooter>
          </DialogContent>
        )}
      </Dialog>
      <Dialog
        open={!!doomed}
        onOpenChange={(o) => {
          if (!o && !busy) setDoomed(null);
        }}
      >
        {doomed && (
          <DialogContent>
            <DialogHeader>
              <DialogTitle>
                {t("instances.deleteTitle", { name: doomed.name })}
              </DialogTitle>
              <DialogDescription>{t("instances.deleteBody")}</DialogDescription>
            </DialogHeader>
            <div className="px-6">
              <Input
                autoFocus
                aria-label={t("instances.name")}
                placeholder={doomed.name}
                value={typed}
                onChange={(e) => setTyped(e.target.value)}
              />
            </div>
            <DialogFooter>
              <Button variant="neutral" onClick={() => setDoomed(null)}>
                {t("common.cancel")}
              </Button>
              <Button
                variant="solid"
                disabled={busy || typed.trim() !== doomed.name}
                onClick={() => void destroy(doomed)}
              >
                {t("instances.deleteConfirm")}
              </Button>
            </DialogFooter>
          </DialogContent>
        )}
      </Dialog>
    </>
  );
}
export function InstanceProviders({
  profile,
  ...props
}: Omit<
  ComponentProps<typeof ProviderList>,
  "currentProviderId" | "onSwitch" | "appId"
> & { profile: Profile }) {
  const { t } = useTranslation(),
    update = useUpdate(),
    o = profile.options;
  const active = o.mode || "direct",
    [view, setView] = useState<AppMode>(active);
  const choose = (p: Provider, mode: AppMode) =>
    void update(profile, {
      mode,
      provider: p.category === "official" ? null : p.id,
    });
  const member = (p: Provider, add: boolean) =>
    void update(profile, {
      members: add
        ? [...new Set([...o.members, p.id])]
        : o.members.filter((id) => id !== p.id),
    });
  const directId =
    active === "direct"
      ? (o.provider ??
        Object.values(props.providers).find((p) => p.category === "official")
          ?.id ??
        null)
      : null;
  const switchMode: SwitchModeProps = {
    active,
    view,
    directId,
    routeId: active === "direct" ? null : o.provider,
    failoverOn: false,
    queue: [],
    stackMembers: new Map(o.members.map((id) => [id, 1])),
    serviceRunning: active !== "direct",
    routingReason: (p) => getRoutingReason("claude-desktop", p, t) ?? "",
    actions: {
      switchDirect: (p) => choose(p, "direct"),
      needsRouteDialog: () => setView("route"),
      exitAndUse: (p) => choose(p, "direct"),
      routeTo: (p) => choose(p, view === "stack" ? "stack" : "route"),
      queueAdd: () => {},
      queueRemove: () => {},
      queueMove: () => {},
      stackAdd: (p) => member(p, true),
      stackRemove: (p) => member(p, false),
      stackSetDefault: (p) => choose(p, "stack"),
    },
  };
  return (
    <>
      <ModeTabs
        modes={["direct", "route", "stack"]}
        active={active}
        view={view}
        onView={setView}
      />
      <div className="min-h-0 flex-1 overflow-y-auto scroll-stable px-6 pb-12 pt-4">
        <ProviderList
          {...props}
          currentProviderId={directId ?? o.provider ?? ""}
          appId="claude-desktop"
          switchMode={switchMode}
          onSwitch={(p) => choose(p, view)}
        />
      </div>
    </>
  );
}
