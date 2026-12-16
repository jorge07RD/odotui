# La TUI de odotui: pestañas, teclas y mouse

Para guiar a Jorge cuando prefiere hacerlo a mano. Todo se puede hacer con clics:
pestañas, filas (el segundo clic abre la fila), casillas, botones (cada uno muestra su tecla),
rueda y arrastre.

## Globales

| Tecla | Acción |
|---|---|
| `Tab` · `1`-`6` | Cambiar de pestaña |
| `p` · clic en el perfil ▾ | Siguiente perfil |
| `↑↓` `jk` · `PgUp` `PgDn` · `Home` `End` | Moverse |
| `←→` `hl` | Cambiar de panel |
| `Enter` | Abrir la fila seleccionada |
| `/` · `Esc` | Filtrar (ignora tildes) · borrar el filtro o cerrar |
| `:` · `≡` | Paleta de comandos |
| `f` | Seguir el final del log |
| `e` | Ver solo los errores del log |
| `y` · clic en una línea roja | Copiar el último error (o ese) con su traceback |
| `C` | Limpiar el log |
| `X` | Cancelar la tarea en curso |
| `T` | Versión de día o de noche |
| `?` · `q` | Ayuda · salir |

## 1 BDs

| Tecla | Acción |
|---|---|
| `r` | Refrescar |
| `m` · `Enter` | Ver los módulos de la BD |
| `s` | Restaurar un backup sobre esta BD |
| `b` | Backup (zip o dump) |
| `c` · `n` | Duplicar · renombrar |
| `x` | Neutralizar (pide la contraseña del administrador) |
| `d` | Borrar (con confirmación) |
| `*` | BD favorita sí/no (también clic en ☆): favoritas arriba, luego la usada más recientemente |
| `i` | Correr Odoo solo con la BD seleccionada (en Instancia, `a` vuelve a todas) |
| `o` · `O` | Conectar: Odoo en el navegador ya dentro, como admin · eligiendo el usuario (selector con filtro) |
| `S` · `P` | `odoo shell` · `psql` interactivos en una ventana de la TUI; todas las teclas son del programa, `Ctrl+D` sale y `Ctrl+Q` la cierra |

## 2 Restaurar

| Tecla | Acción |
|---|---|
| `R` · `Enter` | Restaurar el backup seleccionado (formulario: BD destino, sobrescribir, filestore, neutralizar, contraseña) |
| `r` | Refrescar la lista |

La barra muestra el avance real. Abajo está el historial (las restauraciones de la IA van marcadas).

## 3 Instancia

| Tecla | Acción |
|---|---|
| `s` · `t` · `R` | Iniciar · parar · reiniciar Odoo |
| `i` | Correr Odoo con una sola BD, como en producción: selector con filtro (la que corre sola primero, «Todas las BDs» al final) |
| `a` | Volver a todas las BDs |
| `L` | Seguir o dejar el log |
| `v` | `--dev=all` (solo local, al próximo inicio) |
| `o` | Abrir Odoo en el navegador |
| `c` | Conectar: entrar ya dentro, como admin. Si corre con todas las BDs, pregunta a cuál (favoritas y recientes primero) |

En «Odoo corriendo» cada fila dice «este perfil» o «perfil X», y trae «conectar» (de
cualquier perfil, sin cambiar el activo) y «abrir».

El log se colorea por partes: nivel, BD, logger, peticiones web (método, ruta, estado, tiempo)
y tracebacks con una banda roja.

## 4 Módulos

| Tecla | Acción |
|---|---|
| `/` · clic en la barra | Buscar: nombre técnico, nombre visible, categoría o resumen, sin tildes; `↑↓` eligen fila sin dejar de escribir, `Esc` borra |
| `s` · clic en un chip | Todos · Instalados · Propios · Cambiados · Disponibles |
| `b` · `B` | BD siguiente · anterior |
| `Espacio` · clic en `[ ]` | Marcar |
| `i` · `u` | Instalar · actualizar los marcados (o el seleccionado) |
| `U` | Actualizar los que tienen el código cambiado (⟳) |
| `d` | Desinstalar (con confirmación) |
| `x` | Desmarcar todo |

## 5 Perfiles

| Tecla | Acción |
|---|---|
| `a` · `e` · `d` | Nuevo · editar · borrar |
| `Enter` | Usar este perfil |
| `t` | Probar la conexión (Postgres, contenedores, rutas) |
| `*` | Marcar como perfil por defecto |

## 6 Servidor

Un daemon (`odotui daemon`) cuida **entornos**: una BD de un perfil que se mantiene viva y, si sigue una rama, se despliega sola en cada commit (merge `--ff-only` → `-u` de los addons instalados que cambiaron → reinicio → tests opcionales). La carpeta del repo debe estar limpia y en la rama: recomienda un `git worktree` dedicado. La página web (`http://localhost:8099` por defecto) muestra lo mismo con los logs de cada build.

| Tecla | Acción |
|---|---|
| `D` | Encender o apagar el daemon |
| `w` · `W` | Página web sí/no · abrirla |
| `a` · `e` · `d` | Nuevo entorno · editar · borrar |
| `b` | Build ahora |
| `m` · `g` | Mantener vivo · desplegar solo |
| `o` | Entrar en Odoo como admin |
| `c` | Ajustes del servidor (puerto, intervalo, bind, token) |
| `e` (en el log del build) | Solo errores |
