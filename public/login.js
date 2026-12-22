// The login, over whatever page needs it.

const send = (path, data) => fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(data) });

let open = null;
/** Asks for name and password, then calls `then`. */
export async function signIn(then) {
  if (open) return;
  const { first } = await (await fetch("/api/session")).json();
  const code = new URLSearchParams(location.hash.slice(1)).get("setup");
  const box = document.createElement("dialog");
  open = box;
  box.id = "login";
  box.innerHTML = `<form><h2></h2><p></p>
    <label>Name <input name="user" autocomplete="username" required maxlength="60"></label>
    <label>Password <input name="password" type="password" required></label>
    <button></button><output role="alert"></output></form>`;
  const form = box.firstElementChild, f = form.elements, say = (t) => { form.querySelector("output").textContent = t; };
  form.querySelector("h2").textContent = first ? "Create the first account" : "Log in";
  form.querySelector("p").textContent = !first ? "" : code ? "It protects the page. Other accounts are added in the terminal: architura user add <name>" : "Open the address that Architura printed in the terminal when it started. It ends with #setup=…";
  form.querySelector("button").textContent = first ? "Create account" : "Log in";
  f.password.autocomplete = first ? "new-password" : "current-password";
  if (first) f.password.minLength = 8;
  box.addEventListener("cancel", (e) => e.preventDefault());
  form.onsubmit = async (e) => {
    e.preventDefault();
    say("One moment…");
    form.querySelector("button").disabled = true;
    const data = { user: f.user.value, password: f.password.value };
    const res = await send(first ? "/api/setup" : "/api/login", first ? { ...data, code } : data).catch(() => null);
    form.querySelector("button").disabled = false;
    if (!res) return say("Architura is not running.");
    if (!res.ok) { f.password.value = ""; f.password.focus(); return say((await res.json()).error); }
    if (first) history.replaceState(null, "", location.pathname + location.search);
    box.close(); box.remove(); open = null;
    then();
  };
  document.body.append(box);
  box.showModal();
}

export async function signOut() { await send("/api/logout", {}); location.href = "/"; }
