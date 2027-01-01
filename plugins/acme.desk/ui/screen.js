const nonce = new URLSearchParams(location.hash.slice(1)).get("n");
window.parent.postMessage(
  { ecom: "ui", v: 1, type: "hello", nonce, versions: [1] },
  "*",
);
