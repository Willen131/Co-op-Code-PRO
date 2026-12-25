import { T, useGT, Var } from "gt-react";
import { ChevronDownIcon } from "lucide-react";

import { updateClientSettings, useClientSettings } from "../../hooks/useSettings";
import { useThreadDetailsWidth } from "../chat/useThreadDetailsWidth";
import { ThreadDetailsItemsMenuItems } from "../chat/ThreadDetailsItemsMenu";
import {
  isDefaultThreadDetailsVisibility,
  resolveThreadDetailsVisibility,
  RESET_THREAD_DETAILS_ITEMS,
  THREAD_DETAILS_ITEMS,
} from "../chat/threadDetailsItems";
import { Button } from "../ui/button";
import { Menu, MenuPopup, MenuTrigger } from "../ui/menu";
import { SettingResetButton, SettingsRow } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

export function ThreadDetailsItemsRow() {
  const gt = useGT();
  const searchableSetting = useSearchableSetting();
  const [width, setWidth] = useThreadDetailsWidth();
  const visibility = useClientSettings(resolveThreadDetailsVisibility);
  const enabled = THREAD_DETAILS_ITEMS.filter((item) => visibility[item.id]).length;
  return (
    <>
      <SettingsRow
        {...searchableSetting("thread-details-items")}
        description={gt(
          "Choose what the thread details card shows. You can also right-click the card.",
        )}
        resetAction={
          isDefaultThreadDetailsVisibility(visibility) ? null : (
            <SettingResetButton
              ariaLabel={gt("Reset thread details to default")}
              onClick={() => updateClientSettings(RESET_THREAD_DETAILS_ITEMS)}
            />
          )
        }
        control={
          <Menu>
            <MenuTrigger
              render={
                <Button
                  variant="outline"
                  size="sm"
                  className="w-full justify-between sm:w-40"
                  aria-label={gt("Thread details: {enabled} of {total} on", {
                    enabled,
                    total: THREAD_DETAILS_ITEMS.length,
                  })}
                />
              }
            >
              <T>
                <Var>{enabled}</Var> of <Var>{THREAD_DETAILS_ITEMS.length}</Var> on
              </T>
              <ChevronDownIcon aria-hidden />
            </MenuTrigger>
            <MenuPopup align="end">
              <ThreadDetailsItemsMenuItems />
            </MenuPopup>
          </Menu>
        }
      />
      <SettingsRow
        {...searchableSetting("thread-details-width")}
        devicePreference
        description={gt(
          "Drag the left edge of the sidebar to resize it. The default is 20% of the window width.",
        )}
        control={
          <Button
            variant="outline"
            size="sm"
            disabled={width === null}
            onClick={() => setWidth(null)}
          >
            {gt("Reset to default")}
          </Button>
        }
      />
    </>
  );
}
