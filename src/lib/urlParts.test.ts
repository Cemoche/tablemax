// The rules the URL import and the start-up repair of saved connections (`store.rs`) must
// share (#483, review of #586): where a user info ends, which parameter names are secrets'.
// Both sides read `user-info-cases.json`.
import { expect, test } from "vitest";
import cases from "./user-info-cases.json";
import { droppedParam, isHostPort, isSecretParam, paramName, userInfoEnd } from "./urlParts";
import { strings } from "./strings";

const afterScheme = (text: string) => text.replace(/^[a-z][a-z0-9+.-]*:\/\//i, "");

test.each(cases.userInfo)("the user info of $text is the repair's too", ({ text, userInfo }) => {
  const rest = afterScheme(text);
  const at = userInfoEnd(rest, isHostPort);
  expect(at >= 0 ? rest.slice(0, at) : null).toBe(userInfo);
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
