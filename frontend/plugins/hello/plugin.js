// Фронтенд-плагин hello: единственный контракт — activate({ mount }).
export function activate({ mount }) {
  mount.textContent = 'Привет из плагина hello'
}
