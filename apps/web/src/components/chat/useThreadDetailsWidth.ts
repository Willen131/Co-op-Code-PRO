import * as Schema from "effect/Schema";
import { useLocalStorage } from "../../hooks/useLocalStorage";

const widthSchema = Schema.NullOr(Schema.Finite);

export function useThreadDetailsWidth() {
  return useLocalStorage("coop.threadDetailsWidth", null, widthSchema);
}
