// Shown until the app's server runs. The window then moves on to the interface it serves.
const state = document.getElementById("state");
const again = document.getElementById("again");

async function open() {
  again.hidden = true;
  state.textContent = "Starting…";
  try {
    await window.__TAURI__.core.invoke("open_workspace");
  } catch (error) {
    state.textContent = String(error);
    again.hidden = false;
  }
}

again.addEventListener("click", open);
void open();
