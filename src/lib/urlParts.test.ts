// The rules the URL import and the start-up repair of saved connections (`store.rs`) must
// share (#483, review of #586): where a user info ends, which parameter names are secrets'.
// Both sides read `user-info-cases.json`.
import { expect, test } from "vitest";
import { importConnectionUrl } from "./connectionUrl";
import cases from "./user-info-cases.json";
import { droppedParam, isHostPort, isSecretParam, paramName, userInfoEnd } from "./urlParts";
import { strings } from "./strings";

const afterScheme = (text: string) => text.replace(/^[a-z][a-z0-9+.-]*:\/\//i, "");

const ALL = { mongodb: true, sqlserver: true, redis: true, clickhouse: true };

test.each(cases.userInfo)("the user info of $text is the repair's too", ({ text, userInfo }) => {
  const rest = afterScheme(text);
  const at = userInfoEnd(rest, isHostPort);
  expect(at >= 0 ? rest.slice(0, at) : null).toBe(userInfo);
});

// The readers an import goes through (the generic one and MongoDB's) refuse the text, or read
// the host and password the repair reads: never another host, never a password the repair
// would not find.
test.each(cases.userInfo)("the URL readers agree with the repair on $text, or refuse it", ({ text, host, password }) => {
  for (const scheme of ["postgres", "mongodb"]) {
    const url = `${scheme}://${afterScheme(text)}`;
    const answer = importConnectionUrl(url, ALL);
    if ("error" in answer) continue;
    expect(answer.ok.config.host, url).toBe(host);
    expect(answer.ok.password, url).toBe(password);
  }
});

test("secret parameter names are whole words: the same list as the repair's", () => {
  for (const name of cases.secretNames.secret) expect(isSecretParam(name), name).toBe(true);
  for (const name of cases.secretNames.notSecret) expect(isSecretParam(name), name).toBe(false);
});

test("a message names a parameter by its plain name only", () => {
  // URLSearchParams decodes `password%3Dfixture-pass` into one name holding the value.
  expect(droppedParam("password=fixture-pass")).toBe(strings.url.secretParamDropped("password"));
  expect(droppedParam("password:fixture-pass")).toBe(strings.url.secretParamDropped("password"));
  expect(paramName("app‮name\u0000x")).toBe("app");
  expect(paramName("x".repeat(100))).toHaveLength(40);
});
