import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test } from "vitest";
import { SecretInput } from "../features/connections/SecretInput";
import { watchSecretLeaks } from "./secretLeaks";

// Each test watches a document of its own: the leaks it makes on purpose stay out of the one
// setup.ts watches.
const freshDocument = () => document.implementation.createHTMLDocument("");

test("a password field's value property is no leak; a value attribute is, however it gets there", () => {
  const doc = freshDocument();
  const watch = watchSecretLeaks(doc);
  const pw = doc.createElement("input");
  pw.type = "password";
  pw.id = "pw";
  doc.body.append(pw);
  pw.value = "typed";
  expect(watch.take()).toEqual([]);
  pw.setAttribute("value", "typed");
  expect(watch.take()).toEqual(['<input#pw type="password"> got a value attribute']);
  // Set and removed before the records are read.
  pw.setAttribute("value", "typed");
  pw.removeAttribute("value");
  expect(watch.take()).toHaveLength(1);
  // Attached with one.
  const box = doc.createElement("div");
  box.innerHTML = '<input type="password" value="typed">';
  doc.body.append(box);
  expect(watch.take()).toHaveLength(1);
  // A field that becomes a password field, or secret (a revealed SecretInput), with one.
  const text = doc.createElement("input");
  text.setAttribute("value", "typed");
  doc.body.append(text);
  expect(watch.take()).toEqual([]);
  text.type = "password";
  expect(watch.take()).toHaveLength(1);
  const shown = doc.createElement("input");
  shown.setAttribute("value", "typed");
  doc.body.append(shown);
  shown.setAttribute("data-secret", "");
  expect(watch.take()).toHaveLength(1);
  watch.stop();
});

test("a controlled React password input leaks; a SecretInput does not, revealed or not", async () => {
  const doc = freshDocument();
  const watch = watchSecretLeaks(doc);
  const root = createRoot(doc.body.appendChild(doc.createElement("div")));
  const noop = () => {};
  await act(async () => root.render(<input type="password" aria-label="Secret" value="typed" onChange={noop} />));
  expect(watch.take()).toEqual(['<input type="password" aria-label="Secret"> got a value attribute']);
  await act(async () => root.render(<SecretInput aria-label="Secret" className="" value="typed" onValueChange={noop} />));
  await act(async () => root.render(<SecretInput aria-label="Secret" className="" value="other" onValueChange={noop} revealed />));
  expect(watch.take()).toEqual([]);
  // The same input, revealed and controlled (the pre-#372 URL field): data-secret catches it.
  await act(async () => root.render(<input type="text" data-secret="" value="typed" onChange={noop} />));
  expect(watch.take()).toHaveLength(1);
  await act(async () => root.unmount());
  watch.stop();
});
