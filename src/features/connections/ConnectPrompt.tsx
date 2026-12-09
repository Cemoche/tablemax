import { HostKeyPrompt } from "./HostKeyPrompt";
import { SecretPrompt } from "./SecretPrompt";
import { TlsPrompt } from "./TlsPrompt";
import type { useConnectFlow } from "./useConnectFlow";

interface Props {
  flow: Pick<ReturnType<typeof useConnectFlow>, "prompt" | "submit" | "trust" | "chooseTls" | "cancel">;
  connectionName: string;
}

/** The modal a connect flow currently asks for, if any. */
export function ConnectPrompt({ flow, connectionName }: Props) {
  const p = flow.prompt;
  if (!p) return null;
  if (p.kind === "hostKey") {
    return <HostKeyPrompt host={p.host} fingerprint={p.fingerprint} onTrust={flow.trust} onCancel={flow.cancel} />;
  }
  if (p.kind === "tls") {
    return (
      <TlsPrompt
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
      kind={p.kind}
      connectionName={connectionName}
      error={p.error}
      onSubmit={flow.submit}
      onCancel={flow.cancel}
    />
  );
}
