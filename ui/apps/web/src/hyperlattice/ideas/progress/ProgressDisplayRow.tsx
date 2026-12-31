import { useGT } from "gt-react";
import { SettingResetButton, SettingsRow } from "~/components/settings/settingsLayout";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "~/components/ui/select";
import { useProgressDisplay } from "./useProgressDisplay";

export function ProgressDisplayRow() {
  const gt = useGT();
  const [display, setDisplay] = useProgressDisplay();
  const labels = {
    all: gt`With estimates (default)`,
    measured: gt`Without time estimates`,
    hidden: gt`Off`,
  };
  return (
    <SettingsRow
      devicePreference
      title={gt`Sidebar progress rings`}
      description={gt`Hide time-based estimates to keep reported progress, plan steps, task counts and attention alerts. Turning rings off keeps the usual status icons.`}
      resetAction={
        display !== "all" ? (
          <SettingResetButton
            ariaLabel={gt`Reset sidebar progress rings to default`}
            onClick={() => setDisplay("all")}
          />
        ) : null
      }
      control={
        <Select
          value={display}
          onValueChange={(value) => {
            if (value === "all" || value === "measured" || value === "hidden") setDisplay(value);
          }}
        >
          <SelectTrigger size="sm" aria-label={gt`Sidebar progress rings`}>
            <SelectValue>{labels[display]}</SelectValue>
          </SelectTrigger>
          <SelectPopup align="end" alignItemWithTrigger={false}>
            <SelectItem value="all">{labels.all}</SelectItem>
            <SelectItem value="measured">{labels.measured}</SelectItem>
            <SelectItem value="hidden">{labels.hidden}</SelectItem>
          </SelectPopup>
        </Select>
      }
    />
  );
}
