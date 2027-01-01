import { makeSecretProviderDefinitionRegistry } from "@coop-code/secret-provider-core/shared/definition";
import * as OnePassword from "@coop-code/secret-provider-onepassword/shared/definition";

export const builtInSecretProviderDefinitions = makeSecretProviderDefinitionRegistry([
  OnePassword.definition,
]);
