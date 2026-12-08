import type { ReactNode } from "react";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { ConnectionConfig } from "../../lib/types";
import { blankRedis, redisDatabaseError, redisHostError, redisSeparatorError } from "./connectionDraft";
import { fieldClass, inlineLabelClass, labelClass, rowClass } from "./formStyles";

// The Redis line of the connection form (plan redis-01 Task 2, spec §4 "Connexion"): the
// database, which is an index, and the key separator of the sidebar's tree (spec R7). It
// stands where the other drivers have their Database line, so the form keeps its height.
// Host, port, user, password, TLS and SSH are the form's shared lines.

interface Props {
  cfg: ConnectionConfig;
  onPatch: (p: Partial<ConnectionConfig>) => void;
}

/** What is wrong with a field, in the field column under its line. */
function ErrorRow({ id, children }: { id: string; children: ReactNode }) {
  return (
    <div data-form-row="" className="grid min-h-7 grid-cols-[104px_minmax(0,1fr)] items-center gap-x-3">
      <span />
      <p id={id} role="alert" className="text-sm text-danger-text">
        {children}
      </p>
    </div>
  );
}

/** The id of the message under Host (the form's Host field points to it while it shows). */
export const REDIS_HOST_ERROR_ID = "cf-host-error";

/**
 * Under the form's Host line: a host that is not one (a URL typed there, `redisHostError`).
 * The text is fixed and repeats nothing of the field.
 */
export function RedisHostError({ host }: { host: string }) {
  const error = redisHostError(host);
  return error ? <ErrorRow id={REDIS_HOST_ERROR_ID}>{error}</ErrorRow> : null;
}

/**
 * Database index and key separator on one line. An empty database is database 0 and an
 * empty separator a flat list of keys: both placeholders say so. A value the backend
 * would refuse (`check_redis_config`) is said under the line, and the form holds Save,
 * Test and Connect on it (`redisProblem`).
 */
export function RedisSection({ cfg, onPatch }: Props) {
  const settings = cfg.redis ?? blankRedis();
  const databaseError = redisDatabaseError(cfg.database);
  const separatorError = redisSeparatorError(settings.separator);
  return (
    <>
      <div data-form-row="" className={rowClass}>
        <label htmlFor="cf-database" className={labelClass}>
          {strings.form.database}
        </label>
        <div className="flex min-w-0 items-center gap-2">
          <input
            id="cf-database"
            inputMode="numeric"
            className={fieldClass}
            value={cfg.database ?? ""}
            placeholder={strings.redisForm.databasePlaceholder}
            aria-invalid={databaseError ? true : undefined}
            aria-describedby={databaseError ? "cf-database-error" : undefined}
            onChange={(e) => onPatch({ database: e.target.value || null })}
          />
          <label htmlFor="cf-redis-separator" className={inlineLabelClass}>
            {strings.redisForm.separator}
          </label>
          <input
            id="cf-redis-separator"
            className={`${fieldClass} w-24 shrink-0 font-mono`}
            value={settings.separator}
            placeholder={strings.redisForm.separatorPlaceholder}
            aria-invalid={separatorError ? true : undefined}
            aria-describedby={separatorError ? "cf-redis-separator-error" : undefined}
            {...tip(strings.redisForm.separatorHint)}
            onChange={(e) => onPatch({ redis: { ...settings, separator: e.target.value } })}
          />
        </div>
      </div>
      {databaseError && <ErrorRow id="cf-database-error">{databaseError}</ErrorRow>}
      {separatorError && <ErrorRow id="cf-redis-separator-error">{separatorError}</ErrorRow>}
    </>
  );
}
