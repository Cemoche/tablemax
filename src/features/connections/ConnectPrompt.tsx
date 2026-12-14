import { HostKeyPrompt } from "./HostKeyPrompt";
import { SecretPrompt } from "./SecretPrompt";
import { TlsPrompt } from "./TlsPrompt";
import type { useConnectFlow } from "./useConnectFlow";

interface Props {
  flow: Pick<ReturnType<typeof useConnectFlow>, "prompt" | "promptKey" | "submit" | "trust" | "chooseTls" | "cancel">;
  connectionName: string;
}

/**
 * The modal a connect flow currently asks for, if any. Each question mounts its own modal
 * (`promptKey`): one that replaces another gets its default focus (Cancel) again.
 */
export function ConnectPrompt({ flow, connectionName }: Props) {
  const p = flow.prompt;
  const key = flow.promptKey;
  if (!p) return null;
  if (p.kind === "hostKey") {
    return (
      <HostKeyPrompt key={key} host={p.host} fingerprint={p.fingerprint} onTrust={flow.trust} onCancel={flow.cancel} />
    );
  }
  if (p.kind === "tls") {
    return (
      <TlsPrompt
        key={key}
        problem={p.problem}
        message={p.message}
        onLower={() => flow.chooseTls("lower")}
        onProvideCa={() => flow.chooseTls("ca")}
        onCancel={flow.cancel}
      />
    );
  }
  return (
    <SecretPrompt
      key={key}
      kind={p.kind}
      connectionName={connectionName}
      error={p.error}
      onSubmit={flow.submit}
      onCancel={flow.cancel}
    />
  );
}
